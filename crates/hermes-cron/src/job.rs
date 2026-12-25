//! Cron job definition and related types.

use std::sync::OnceLock;

use chrono::{DateTime, Local, NaiveDateTime, TimeDelta, TimeZone, Utc};
use chrono_tz::Tz;
use cron::Schedule;
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// JobStatus
// ---------------------------------------------------------------------------

/// Status of a cron job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    /// Job is active and will be scheduled.
    Active,
    /// Job is paused and will not be scheduled.
    Paused,
    /// Job has completed its repeat count.
    Completed,
    /// Job failed during its last execution.
    Failed,
}

impl std::fmt::Display for JobStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JobStatus::Active => write!(f, "active"),
            JobStatus::Paused => write!(f, "paused"),
            JobStatus::Completed => write!(f, "completed"),
            JobStatus::Failed => write!(f, "failed"),
        }
    }
}

// ---------------------------------------------------------------------------
// ModelConfig
// ---------------------------------------------------------------------------

/// Optional model configuration override for a cron job.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelConfig {
    /// Provider name override (e.g. "openai", "anthropic").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Model name override (e.g. "gpt-4o", "claude-3-5-sonnet").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

// ---------------------------------------------------------------------------
// DeliverTarget / DeliverConfig
// ---------------------------------------------------------------------------

/// Target platform for delivering cron job results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliverTarget {
    /// Return results to the origin (caller).
    Origin,
    /// Deliver locally (e.g. write to file, log).
    Local,
    /// Deliver via Telegram.
    Telegram,
    /// Deliver via Discord.
    Discord,
    /// Deliver via Slack.
    Slack,
    /// Deliver via Email.
    Email,
    /// Deliver via WhatsApp.
    WhatsApp,
    /// Deliver via Signal.
    Signal,
    /// Deliver via Matrix.
    Matrix,
    /// Deliver via Mattermost.
    Mattermost,
    /// Deliver via DingTalk.
    DingTalk,
    /// Deliver via Feishu.
    Feishu,
    /// Deliver via WeCom.
    WeCom,
    /// Deliver via WeChat.
    Weixin,
    /// Deliver via BlueBubbles (iMessage).
    BlueBubbles,
    /// Deliver via SMS.
    Sms,
    /// Deliver via Home Assistant.
    HomeAssistant,
}

impl DeliverTarget {
    /// The gateway adapter name of this target and the target of each name.
    const PLATFORMS: [(&'static str, DeliverTarget); 15] = [
        ("telegram", DeliverTarget::Telegram),
        ("discord", DeliverTarget::Discord),
        ("slack", DeliverTarget::Slack),
        ("email", DeliverTarget::Email),
        ("whatsapp", DeliverTarget::WhatsApp),
        ("signal", DeliverTarget::Signal),
        ("matrix", DeliverTarget::Matrix),
        ("mattermost", DeliverTarget::Mattermost),
        ("dingtalk", DeliverTarget::DingTalk),
        ("feishu", DeliverTarget::Feishu),
        ("wecom", DeliverTarget::WeCom),
        ("weixin", DeliverTarget::Weixin),
        ("bluebubbles", DeliverTarget::BlueBubbles),
        ("sms", DeliverTarget::Sms),
        ("homeassistant", DeliverTarget::HomeAssistant),
    ];

    /// `None` for `origin` and `local`: no chat gets the result.
    pub fn platform_name(&self) -> Option<&'static str> {
        Self::PLATFORMS
            .iter()
            .find(|(_, target)| target == self)
            .map(|(name, _)| *name)
    }
}

/// Delivery configuration for a cron job's results.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DeliverConfig {
    /// The target platform for delivery.
    pub target: DeliverTarget,
    /// Platform-specific identifier (e.g. chat_id, channel, email address).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
}

impl DeliverConfig {
    /// Read `local`, `telegram` or `telegram:<chat id>`.
    pub fn parse(text: &str) -> Option<Self> {
        let (name, chat) = match text.trim().split_once(':') {
            Some((name, chat)) => (name, Some(chat.trim().to_string())),
            None => (text.trim(), None),
        };
        let name = name.to_ascii_lowercase();
        let target = match name.as_str() {
            "local" => DeliverTarget::Local,
            name => DeliverTarget::PLATFORMS
                .iter()
                .find(|(known, _)| *known == name)
                .map(|(_, target)| target.clone())?,
        };
        Some(Self {
            target,
            platform: chat.filter(|chat| !chat.is_empty()),
        })
    }
}

// ---------------------------------------------------------------------------
// CronJob
// ---------------------------------------------------------------------------

/// A scheduled cron job that runs an agent prompt on a recurring basis.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CronJob {
    /// Unique identifier (UUID).
    pub id: String,
    /// Human-readable name for this job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// `every 30m`, `in 2h`, an ISO time or a cron expression ("0 9 * * *").
    pub schedule: String,
    /// The prompt to send to the agent when this job fires.
    pub prompt: String,
    /// Skills to load for the agent (by name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<Vec<String>>,
    /// Optional model configuration override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelConfig>,
    /// Optional delivery configuration for results.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliver: Option<DeliverConfig>,
    /// Current status of the job.
    #[serde(default = "default_job_status")]
    pub status: JobStatus,
    /// When this job was created.
    pub created_at: DateTime<Utc>,
    /// When this job was last executed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run: Option<DateTime<Utc>>,
    /// When this job is next scheduled to run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run: Option<DateTime<Utc>>,
    /// Maximum number of times to repeat this job (None = unlimited).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat: Option<u32>,
    /// Number of times this job has been executed so far.
    #[serde(default)]
    pub run_count: u32,
    /// Optional script content to execute instead of an agent prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    /// Why the last run failed; `None` after a run that succeeded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

fn default_job_status() -> JobStatus {
    JobStatus::Active
}

/// Write the weekday numbers of cron (0 or 7 is Sunday) as names: the `cron`
/// crate counts Sunday as 1. Names, `*` and bad input stay as they are.
fn weekday_names(field: &str) -> String {
    const NAMES: [&str; 7] = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];
    let translate = |item: &str| -> Option<String> {
        let (range, step) = match item.split_once('/') {
            Some((range, step)) => (range, Some(step.parse::<usize>().ok().filter(|s| *s > 0)?)),
            None => (item, None),
        };
        let (from, to) = match range.split_once('-') {
            Some((from, to)) => (from.parse::<usize>().ok()?, to.parse::<usize>().ok()?),
            None => {
                let day = range.parse::<usize>().ok()?;
                (day, if step.is_some() { 7 } else { day })
            }
        };
        if from > to || to > 7 {
            return None;
        }
        let days: Vec<&str> = (from..=to)
            .step_by(step.unwrap_or(1))
            .map(|day| NAMES[day % 7])
            .collect();
        Some(days.join(","))
    };
    let items: Vec<String> = field
        .split(',')
        .map(|item| translate(item).unwrap_or_else(|| item.to_string()))
        .collect();
    items.join(",")
}

/// What the `schedule` text of a job says.
enum Timing {
    /// `every 30m`, or a bare `30m`.
    Every(TimeDelta),
    /// `in 30m`: one run.
    In(TimeDelta),
    /// An ISO time: one run.
    At(DateTime<Utc>),
    /// A cron expression.
    Cron(Box<Schedule>),
}

impl Timing {
    fn parse(schedule: &str, zone: Option<Tz>) -> Option<Self> {
        let text = schedule.trim();
        let lower = text.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("every ") {
            return duration(rest).map(Self::Every);
        }
        if let Some(rest) = lower.strip_prefix("in ") {
            return duration(rest).map(Self::In);
        }
        if let Some(step) = duration(text) {
            return Some(Self::Every(step));
        }
        if let Some(at) = iso_time(text, zone) {
            return Some(Self::At(at));
        }
        let normalized = normalize_cron_expr(text);
        match normalized.parse::<Schedule>() {
            Ok(cron) => Some(Self::Cron(Box::new(cron))),
            Err(e) => {
                tracing::warn!("Failed to parse cron expression '{}': {}", normalized, e);
                None
            }
        }
    }

    /// The next run after `after`. Cron fields are wall-clock times of `zone`.
    fn next(
        &self,
        created_at: DateTime<Utc>,
        after: DateTime<Utc>,
        zone: Option<Tz>,
    ) -> Option<DateTime<Utc>> {
        match self {
            Self::Every(step) => after.checked_add_signed(*step),
            Self::In(delay) => created_at
                .checked_add_signed(*delay)
                .filter(|at| *at > after),
            Self::At(at) => Some(*at).filter(|at| *at > after),
            Self::Cron(cron) => match zone {
                Some(zone) => cron
                    .after(&after.with_timezone(&zone))
                    .next()
                    .map(|at| at.with_timezone(&Utc)),
                None => cron
                    .after(&after.with_timezone(&Local))
                    .next()
                    .map(|at| at.with_timezone(&Utc)),
            },
        }
    }
}

/// `30m`, `2h`, `1 day`, `hour`.
fn duration(text: &str) -> Option<TimeDelta> {
    let text = text.trim().to_ascii_lowercase();
    let unit = text.trim_start_matches(|c: char| c.is_ascii_digit());
    let count = &text[..text.len() - unit.len()];
    let count: i64 = if count.is_empty() {
        1
    } else {
        count.parse().ok()?
    };
    let minutes = match unit.trim_start() {
        "m" | "min" | "mins" | "minute" | "minutes" => 1,
        "h" | "hr" | "hrs" | "hour" | "hours" => 60,
        "d" | "day" | "days" => 24 * 60,
        _ => return None,
    };
    TimeDelta::try_minutes(count.checked_mul(minutes)?).filter(|d| *d > TimeDelta::zero())
}

/// `2026-02-03T14:00[:00]`; without an offset it is a wall-clock time of `zone`.
fn iso_time(text: &str, zone: Option<Tz>) -> Option<DateTime<Utc>> {
    if let Ok(at) = DateTime::parse_from_rfc3339(text) {
        return Some(at.with_timezone(&Utc));
    }
    let wall = [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
    ]
    .iter()
    .find_map(|format| NaiveDateTime::parse_from_str(text, format).ok())?;
    match zone {
        Some(zone) => zone
            .from_local_datetime(&wall)
            .earliest()
            .map(|at| at.with_timezone(&Utc)),
        None => Local
            .from_local_datetime(&wall)
            .earliest()
            .map(|at| at.with_timezone(&Utc)),
    }
}

/// HERMES_TIMEZONE, else `timezone` of config.yaml, as in the Python Hermes.
/// `None` is the zone of the system.
fn configured_zone() -> Option<Tz> {
    static ZONE: OnceLock<Option<Tz>> = OnceLock::new();
    *ZONE.get_or_init(|| {
        let name = std::env::var("HERMES_TIMEZONE")
            .ok()
            .filter(|name| !name.trim().is_empty())
            .or_else(|| hermes_config::load_config(None).ok()?.timezone)?;
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        let zone = name.parse().ok();
        if zone.is_none() {
            tracing::warn!("Unknown timezone '{name}': cron uses the zone of the system");
        }
        zone
    })
}

/// Normalize a cron expression to the 7-field format of the `cron` crate.
///
/// - 5 fields: `min hour dom month dow` -> `0 min hour dom month dow *`
/// - 6 fields: `sec min hour dom month dow` -> `sec min hour dom month dow *`
/// - 7 fields: already in the crate's layout
fn normalize_cron_expr(expr: &str) -> String {
    let mut parts: Vec<String> = expr.split_whitespace().map(str::to_string).collect();
    let weekday = match parts.len() {
        5 => 4,
        6 | 7 => 5,
        _ => return expr.trim().to_string(),
    };
    parts[weekday] = weekday_names(&parts[weekday]);
    match parts.len() {
        5 => format!("0 {} *", parts.join(" ")),
        6 => format!("{} *", parts.join(" ")),
        _ => parts.join(" "),
    }
}

impl CronJob {
    /// Create a new CronJob with a generated UUID and the given schedule/prompt.
    pub fn new(schedule: impl Into<String>, prompt: impl Into<String>) -> Self {
        let schedule = schedule.into();
        let now = Utc::now();
        let zone = configured_zone();
        let next_run = Timing::parse(&schedule, zone).and_then(|t| t.next(now, now, zone));
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            name: None,
            schedule,
            prompt: prompt.into(),
            skills: None,
            model: None,
            deliver: None,
            status: JobStatus::Active,
            created_at: now,
            last_run: None,
            next_run,
            repeat: None,
            run_count: 0,
            script: None,
            last_error: None,
        }
    }

    /// Validate the cron job definition.
    ///
    /// Checks:
    /// - The schedule is a valid cron expression
    /// - The prompt is non-empty (or a script is provided)
    /// - The repeat value is not zero
    pub fn validate(&self) -> Result<(), String> {
        // Validate schedule
        if self.schedule.trim().is_empty() {
            return Err("Schedule expression cannot be empty".to_string());
        }
        let Some(timing) = Timing::parse(&self.schedule, configured_zone()) else {
            return Err(format!(
                "Invalid schedule '{}': use 'every 30m', 'in 2h', '2026-02-03T14:00' or a cron \
                 expression such as '0 9 * * *'",
                self.schedule
            ));
        };
        if matches!(timing, Timing::At(at) if at <= self.created_at) {
            return Err(format!("The time '{}' is in the past", self.schedule));
        }

        // Validate prompt or script
        if self.prompt.trim().is_empty()
            && self.script.as_ref().map_or(true, |s| s.trim().is_empty())
        {
            return Err("Either prompt or script must be non-empty".to_string());
        }

        // Validate repeat
        if let Some(repeat) = self.repeat {
            if repeat == 0 {
                return Err("Repeat count must be greater than zero if specified".to_string());
            }
        }

        Ok(())
    }

    /// The next run of the schedule after `after`; `None` when there is none.
    pub fn compute_next_run(&self, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let zone = configured_zone();
        Timing::parse(&self.schedule, zone)?.next(self.created_at, after, zone)
    }

    /// Check whether this job is due to run at the given time.
    pub fn is_due(&self, now: DateTime<Utc>) -> bool {
        if self.status != JobStatus::Active {
            return false;
        }
        match self.next_run {
            Some(next) => now >= next,
            None => false,
        }
    }

    /// Mark the job as having just been run: increment run_count, set last_run,
    /// and compute next_run. Returns false if the job has reached its repeat limit.
    pub fn mark_executed(&mut self, now: DateTime<Utc>) -> bool {
        self.run_count += 1;
        self.last_run = Some(now);
        self.last_error = None;

        // A one-time schedule or the repeat limit ends the job.
        let once = matches!(
            Timing::parse(&self.schedule, configured_zone()),
            Some(Timing::In(_) | Timing::At(_))
        );
        if once || self.repeat.is_some_and(|repeat| self.run_count >= repeat) {
            self.status = JobStatus::Completed;
            self.next_run = None;
            return false;
        }

        // Schedule next run
        self.next_run = self.compute_next_run(now);
        true
    }

    /// Record a failed run. The job keeps its schedule: a repeat job runs again,
    /// and a job at its repeat limit ends as `Failed`.
    pub fn mark_failed(&mut self, now: DateTime<Utc>, error: String) {
        if !self.mark_executed(now) {
            self.status = JobStatus::Failed;
        }
        self.last_error = Some(error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_job_new() {
        let job = CronJob::new("0 9 * * *", "Say hello");
        assert_eq!(job.status, JobStatus::Active);
        assert_eq!(job.run_count, 0);
        assert!(job.next_run.is_some());
        assert!(job.id.len() > 0);
    }

    #[test]
    fn test_validate_valid() {
        let job = CronJob::new("0 9 * * *", "Say hello");
        assert!(job.validate().is_ok());
    }

    #[test]
    fn test_validate_empty_schedule() {
        let mut job = CronJob::new("", "Say hello");
        job.schedule = "".to_string();
        assert!(job.validate().is_err());
    }

    #[test]
    fn test_validate_empty_prompt() {
        let mut job = CronJob::new("0 9 * * *", "");
        job.prompt = "".to_string();
        assert!(job.validate().is_err());
    }

    fn utc(time: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(time)
            .unwrap()
            .with_timezone(&Utc)
    }

    /// The next run of `schedule` created at 10:00 UTC, with cron times in `zone`.
    fn next(schedule: &str, zone: Option<Tz>) -> Option<DateTime<Utc>> {
        let now = utc("2026-01-15T10:00:00Z");
        Timing::parse(schedule, zone)?.next(now, now, zone)
    }

    #[test]
    fn an_interval_runs_after_its_length() {
        let half_past = Some(utc("2026-01-15T10:30:00Z"));
        assert_eq!(next("every 30m", None), half_past);
        assert_eq!(next("30m", None), half_past);
        assert_eq!(next("Every 30 minutes", None), half_past);
        assert_eq!(next("every 2h", None), Some(utc("2026-01-15T12:00:00Z")));
        assert_eq!(next("every day", None), Some(utc("2026-01-16T10:00:00Z")));
        assert_eq!(next("every 0m", None), None);
        assert_eq!(next("every 5 weeks", None), None);
    }

    #[test]
    fn cron_and_iso_times_are_wall_clock_times_of_the_zone() {
        let zone = Some(chrono_tz::Europe::Moscow);
        assert_eq!(next("0 15 * * *", zone), Some(utc("2026-01-15T12:00:00Z")));
        assert_eq!(
            next("2026-01-15T15:00", zone),
            Some(utc("2026-01-15T12:00:00Z"))
        );
        assert_eq!(
            next("2026-01-15T15:00:00+01:00", zone),
            Some(utc("2026-01-15T14:00:00Z"))
        );
        assert_eq!(next("2026-01-15T09:00:00Z", zone), None);
    }

    #[test]
    fn a_one_time_job_ends_after_its_run() {
        let mut job = CronJob::new("in 30m", "Say hello");
        assert_eq!(job.next_run, Some(job.created_at + TimeDelta::minutes(30)));
        // The scheduler claims the run at its time: no second run is left.
        let due = job.created_at + TimeDelta::minutes(30);
        assert_eq!(job.compute_next_run(due), None);
        assert!(!job.mark_executed(due));
        assert_eq!(job.status, JobStatus::Completed);
        assert_eq!(job.next_run, None);
    }

    #[test]
    fn a_time_in_the_past_is_refused() {
        let job = CronJob::new("2020-01-01T09:00", "Say hello");
        assert_eq!(
            job.validate(),
            Err("The time '2020-01-01T09:00' is in the past".to_string())
        );
    }

    #[test]
    fn test_validate_zero_repeat() {
        let mut job = CronJob::new("0 9 * * *", "Say hello");
        job.repeat = Some(0);
        assert!(job.validate().is_err());
    }

    #[test]
    fn test_is_due() {
        let job = CronJob::new("* * * * *", "Say hello");
        // A minutely job: next_run is in the next minute.
        // is_due returns true when now >= next_run, so it might not be due yet
        // if we just created it. Instead, verify that next_run is set and is
        // in the near future.
        assert!(job.next_run.is_some());
        let next = job.next_run.unwrap();
        // next_run should be within the next 2 minutes
        let diff = next - Utc::now();
        assert!(
            diff.num_seconds() >= 0 && diff.num_seconds() <= 120,
            "next_run should be within the next 2 minutes, got {}s",
            diff.num_seconds()
        );
    }

    #[test]
    fn test_is_due_paused() {
        let mut job = CronJob::new("* * * * *", "Say hello");
        job.status = JobStatus::Paused;
        assert!(!job.is_due(Utc::now()));
    }

    #[test]
    fn test_mark_executed_increments() {
        let mut job = CronJob::new("* * * * *", "Say hello");
        let now = Utc::now();
        let result = job.mark_executed(now);
        assert!(result);
        assert_eq!(job.run_count, 1);
        assert_eq!(job.last_run, Some(now));
        assert!(job.next_run.is_some());
    }

    #[test]
    fn test_mark_executed_repeat_limit() {
        let mut job = CronJob::new("* * * * *", "Say hello");
        job.repeat = Some(1);
        let now = Utc::now();
        let result = job.mark_executed(now);
        assert!(!result);
        assert_eq!(job.status, JobStatus::Completed);
        assert!(job.next_run.is_none());
    }

    #[test]
    fn a_failed_run_of_a_repeat_job_keeps_the_next_run() {
        let mut job = CronJob::new("* * * * *", "Say hello");
        let now = Utc::now();
        job.mark_failed(now, "no network".into());
        assert_eq!(job.status, JobStatus::Active);
        assert!(job.next_run.is_some_and(|next| next > now));
        assert_eq!(job.last_error.as_deref(), Some("no network"));
    }

    #[test]
    fn a_failed_last_run_ends_the_job_as_failed() {
        let mut job = CronJob::new("* * * * *", "Say hello");
        job.repeat = Some(1);
        job.mark_failed(Utc::now(), "no network".into());
        assert_eq!(job.status, JobStatus::Failed);
        assert!(job.next_run.is_none());
    }

    /// Days of the next fires of `schedule`, counted from Wednesday 2026-12-23.
    fn fire_days(schedule: &str, count: usize) -> Vec<String> {
        let job = CronJob::new(schedule, "x");
        let mut at: DateTime<Utc> = "2026-12-23T00:00:00Z".parse().unwrap();
        (0..count)
            .map(|_| {
                at = job.compute_next_run(at).expect(schedule);
                at.format("%a").to_string()
            })
            .collect()
    }

    #[test]
    fn weekday_numbers_follow_cron_where_sunday_is_zero() {
        assert_eq!(fire_days("0 9 * * 1", 1), ["Mon"]);
        assert_eq!(fire_days("0 9 * * 0", 1), ["Sun"]);
        assert_eq!(fire_days("0 9 * * 7", 1), ["Sun"]);
        assert_eq!(
            fire_days("0 9 * * 1-5", 5),
            ["Wed", "Thu", "Fri", "Mon", "Tue"]
        );
        assert_eq!(fire_days("0 9 * * 5-7", 3), ["Fri", "Sat", "Sun"]);
        assert_eq!(fire_days("0 9 * * 1,3", 2), ["Wed", "Mon"]);
        assert_eq!(fire_days("0 9 * * */2", 3), ["Thu", "Sat", "Sun"]);
        assert_eq!(fire_days("0 9 * * MON-TUE", 2), ["Mon", "Tue"]);
        assert_eq!(fire_days("0 0 9 * * 1", 1), ["Mon"]);
    }

    #[test]
    fn test_job_status_display() {
        assert_eq!(JobStatus::Active.to_string(), "active");
        assert_eq!(JobStatus::Paused.to_string(), "paused");
        assert_eq!(JobStatus::Completed.to_string(), "completed");
        assert_eq!(JobStatus::Failed.to_string(), "failed");
    }

    #[test]
    fn test_serde_roundtrip() {
        let job = CronJob::new("0 9 * * *", "Say hello");
        let json = serde_json::to_string(&job).unwrap();
        let parsed: CronJob = serde_json::from_str(&json).unwrap();
        assert_eq!(job, parsed);
    }
}
