//! Cron scheduler engine.
//!
//! The `CronScheduler` manages the lifecycle of cron jobs: creation, listing,
//! updating, pausing, resuming, removal, and execution. It runs a background
//! loop that polls for due jobs (default every 60s, overridable via
//! `HERMES_CRON_TICK_SECS`) and dispatches them to the `CronRunner`.

use std::collections::HashMap;
use std::sync::Arc;

use chrono::Utc;
use hermes_core::AgentResult;
use tokio::sync::{broadcast, Mutex, Notify};
use tokio::time::{self, Duration};

use crate::completion::CronCompletionEvent;
use crate::job::{CronJob, JobStatus};
use crate::persistence::JobPersistence;
use crate::runner::CronRunner;

/// Background poll interval for due jobs. Default **60** seconds.
///
/// Override with **`HERMES_CRON_TICK_SECS`** (integer **1–300**) for integration tests
/// or local debugging; values outside the range are clamped.
fn cron_poll_interval() -> Duration {
    let secs = std::env::var("HERMES_CRON_TICK_SECS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(60)
        .clamp(1, 300);
    Duration::from_secs(secs)
}

/// Why a run failed: the agent did not start, or it ended on an error.
fn run_failure(outcome: &Result<AgentResult, CronError>) -> Option<String> {
    match outcome {
        Ok(result) => result.error.clone(),
        Err(e) => Some(e.to_string()),
    }
}

// ---------------------------------------------------------------------------
// CronError
// ---------------------------------------------------------------------------

/// Errors that can occur during cron scheduler operations.
#[derive(Debug, thiserror::Error)]
pub enum CronError {
    #[error("Job not found: {0}")]
    JobNotFound(String),

    #[error("Invalid job: {0}")]
    InvalidJob(String),

    #[error("Job already exists: {0}")]
    JobAlreadyExists(String),

    #[error("Job is paused: {0}")]
    JobPaused(String),

    #[error("Job is completed: {0}")]
    JobCompleted(String),

    #[error("Agent error: {0}")]
    Agent(#[from] hermes_core::AgentError),

    #[error("Persistence error: {0}")]
    Persistence(String),

    #[error("Scheduler error: {0}")]
    Scheduler(String),
}

// ---------------------------------------------------------------------------
// CronScheduler
// ---------------------------------------------------------------------------

/// The cron scheduler manages cron jobs and runs a background loop that
/// dispatches due jobs to the runner.
pub struct CronScheduler {
    /// In-memory job store.
    jobs: Arc<Mutex<HashMap<String, CronJob>>>,
    /// Persistence backend.
    persistence: Arc<dyn JobPersistence>,
    /// Job runner.
    runner: Arc<CronRunner>,
    /// Optional broadcast of job completion (e.g. gateway HTTP webhooks).
    completion_tx: Option<broadcast::Sender<CronCompletionEvent>>,
    /// Notification handle to stop the scheduler loop.
    stop_notify: Arc<Notify>,
    /// Whether the scheduler loop is running.
    running: Arc<Mutex<bool>>,
}

impl CronScheduler {
    /// Create a new cron scheduler.
    pub fn new(persistence: Arc<dyn JobPersistence>, runner: Arc<CronRunner>) -> Self {
        Self {
            jobs: Arc::new(Mutex::new(HashMap::new())),
            persistence,
            runner,
            completion_tx: None,
            stop_notify: Arc::new(Notify::new()),
            running: Arc::new(Mutex::new(false)),
        }
    }

    /// How many jobs run now.
    pub fn running_jobs(&self) -> usize {
        self.runner.running_jobs()
    }

    /// Receive [`CronCompletionEvent`] on every finished run (scheduled or manual).
    pub fn set_completion_broadcast(&mut self, tx: broadcast::Sender<CronCompletionEvent>) {
        self.completion_tx = Some(tx);
    }

    fn emit_completion(
        tx: &Option<broadcast::Sender<CronCompletionEvent>>,
        job: &CronJob,
        trigger: &'static str,
        outcome: Result<&AgentResult, String>,
    ) {
        let Some(sender) = tx else {
            return;
        };
        let ev = CronCompletionEvent::new(job, trigger, outcome);
        if let Err(e) = sender.send(ev) {
            tracing::debug!("cron completion broadcast dropped: {}", e);
        }
    }

    /// Load persisted jobs into the scheduler.
    ///
    /// Call this before `start()` to re-register jobs from the previous session.
    pub async fn load_persisted_jobs(&self) -> Result<(), CronError> {
        let jobs = self
            .persistence
            .load_jobs()
            .await
            .map_err(|e| CronError::Persistence(e.to_string()))?;

        let mut guard = self.jobs.lock().await;
        for job in jobs {
            tracing::info!(
                "Loaded persisted job '{}' ({})",
                job.name.as_deref().unwrap_or(&job.id),
                job.id
            );
            guard.insert(job.id.clone(), job);
        }

        tracing::info!("Loaded {} persisted cron jobs", guard.len());
        Ok(())
    }

    /// Start the scheduler loop in the background.
    ///
    /// The loop sleeps (see [`cron_poll_interval`]) then dispatches due jobs.
    /// Returns immediately; the loop runs as a spawned tokio task.
    pub async fn start(&self) {
        let mut running = self.running.lock().await;
        if *running {
            tracing::warn!("Scheduler is already running");
            return;
        }
        *running = true;
        drop(running);

        tracing::info!("Starting cron scheduler");

        let jobs = self.jobs.clone();
        let runner = self.runner.clone();
        let persistence = self.persistence.clone();
        let completion_tx = self.completion_tx.clone();
        let stop_notify = self.stop_notify.clone();
        let running_flag = self.running.clone();

        tokio::spawn(async move {
            loop {
                // Check if we should stop
                if !*running_flag.lock().await {
                    break;
                }

                // Wait for next poll tick or stop signal
                tokio::select! {
                    _ = time::sleep(cron_poll_interval()) => {
                        // Tick: check for due jobs
                    }
                    _ = stop_notify.notified() => {
                        tracing::info!("Scheduler received stop signal");
                        break;
                    }
                }

                // The disk is the store that the `cronjob` tool and `hermes cron` write.
                if let Err(e) = Self::sync(&jobs, &persistence).await {
                    tracing::error!("Failed to read cron jobs: {e}");
                    continue;
                }
                let now = Utc::now();
                let due: Vec<CronJob> = jobs
                    .lock()
                    .await
                    .values()
                    .filter(|job| job.is_due(now))
                    .cloned()
                    .collect();

                for mut job in due {
                    // Claim the run before it starts, so that no other scheduler repeats it.
                    job.next_run = job.compute_next_run(now);
                    if let Err(e) = persistence.save_job(&job).await {
                        tracing::error!("Failed to persist job '{}': {}", job.id, e);
                        continue;
                    }

                    tracing::info!(
                        "Executing cron job '{}' ({})",
                        job.name.as_deref().unwrap_or(&job.id),
                        job.id
                    );
                    let outcome = runner.run_job(&job).await;
                    match &outcome {
                        Ok(result) => {
                            tracing::info!(
                                "Cron job '{}' ended (turns: {})",
                                job.id,
                                result.total_turns
                            );
                            Self::emit_completion(&completion_tx, &job, "schedule", Ok(result));
                        }
                        Err(e) => {
                            tracing::error!("Cron job '{}' failed: {}", job.id, e);
                            Self::emit_completion(
                                &completion_tx,
                                &job,
                                "schedule",
                                Err(e.to_string()),
                            );
                        }
                    }

                    // The job can be changed or removed while it ran: mark the stored one.
                    if let Err(e) = Self::sync(&jobs, &persistence).await {
                        tracing::error!("Failed to read cron jobs: {e}");
                    }
                    let Some(mut stored) = jobs.lock().await.get(&job.id).cloned() else {
                        continue;
                    };
                    match run_failure(&outcome) {
                        None => {
                            stored.mark_executed(now);
                        }
                        Some(error) => stored.mark_failed(now, error),
                    }
                    jobs.lock().await.insert(stored.id.clone(), stored.clone());
                    if let Err(e) = persistence.save_job(&stored).await {
                        tracing::error!("Failed to persist job '{}': {}", stored.id, e);
                    }
                }
            }

            tracing::info!("Scheduler loop exited");
        });
    }

    /// Replace the jobs in memory with the jobs in the store: another process or the
    /// `cronjob` tool writes the store while this scheduler runs.
    async fn sync(
        jobs: &Mutex<HashMap<String, CronJob>>,
        persistence: &Arc<dyn JobPersistence>,
    ) -> Result<(), CronError> {
        let mut guard = jobs.lock().await;
        let stored = persistence
            .load_jobs()
            .await
            .map_err(|e| CronError::Persistence(e.to_string()))?;
        *guard = stored
            .into_iter()
            .map(|job| (job.id.clone(), job))
            .collect();
        Ok(())
    }

    /// Run the job at the next tick of the running scheduler, whatever its schedule.
    pub async fn trigger_job(&self, id: &str) -> Result<(), CronError> {
        let mut job = self
            .get_job(id)
            .await
            .ok_or_else(|| CronError::JobNotFound(id.to_string()))?;
        if job.status == JobStatus::Completed {
            return Err(CronError::JobCompleted(id.to_string()));
        }
        job.status = JobStatus::Active;
        job.next_run = Some(Utc::now());
        self.update_job(id, job).await
    }

    /// Stop the scheduler loop.
    pub async fn stop(&self) {
        let mut running = self.running.lock().await;
        if !*running {
            tracing::warn!("Scheduler is not running");
            return;
        }
        *running = false;
        drop(running);

        self.stop_notify.notify_waiters();
        tracing::info!("Cron scheduler stopped");
    }

    /// Check if the scheduler is currently running.
    pub async fn is_running(&self) -> bool {
        *self.running.lock().await
    }

    /// Create a new cron job.
    ///
    /// Validates the job, generates a UUID if needed, computes the next run
    /// time, persists it, and registers it in memory.
    pub async fn create_job(&self, mut job: CronJob) -> Result<String, CronError> {
        // Validate
        job.validate().map_err(CronError::InvalidJob)?;

        // Generate UUID if empty
        if job.id.is_empty() {
            job.id = uuid::Uuid::new_v4().to_string();
        }

        let id = job.id.clone();
        let schedule = job.schedule.clone();

        // Check for duplicate
        {
            let guard = self.jobs.lock().await;
            if guard.contains_key(&id) {
                return Err(CronError::JobAlreadyExists(id));
            }
        }

        // Compute next_run if not set
        if job.next_run.is_none() && job.status == JobStatus::Active {
            job.next_run = job.compute_next_run(Utc::now());
        }

        // Persist
        self.persistence
            .save_job(&job)
            .await
            .map_err(|e| CronError::Persistence(e.to_string()))?;

        // Register in memory
        {
            let mut guard = self.jobs.lock().await;
            guard.insert(id.clone(), job);
        }

        tracing::info!("Created cron job '{}' ({})", id, schedule);
        Ok(id)
    }

    /// Read the store into memory; on a read error the jobs in memory stay.
    async fn refresh(&self) {
        if let Err(e) = Self::sync(&self.jobs, &self.persistence).await {
            tracing::warn!("Failed to read cron jobs: {e}");
        }
    }

    /// List all registered cron jobs.
    pub async fn list_jobs(&self) -> Vec<CronJob> {
        self.refresh().await;
        let guard = self.jobs.lock().await;
        guard.values().cloned().collect()
    }

    /// Get a specific job by ID.
    pub async fn get_job(&self, id: &str) -> Option<CronJob> {
        self.refresh().await;
        let guard = self.jobs.lock().await;
        guard.get(id).cloned()
    }

    /// Update an existing cron job.
    pub async fn update_job(&self, id: &str, updated: CronJob) -> Result<(), CronError> {
        // Validate the updated job
        updated.validate().map_err(CronError::InvalidJob)?;

        self.refresh().await;
        let mut guard = self.jobs.lock().await;
        if !guard.contains_key(id) {
            return Err(CronError::JobNotFound(id.to_string()));
        }

        // Ensure the ID stays consistent
        let mut job = updated;
        job.id = id.to_string();

        // Recompute next_run if schedule changed
        if job.status == JobStatus::Active && job.next_run.is_none() {
            job.next_run = job.compute_next_run(Utc::now());
        }

        // Persist
        self.persistence
            .save_job(&job)
            .await
            .map_err(|e| CronError::Persistence(e.to_string()))?;

        guard.insert(id.to_string(), job);
        Ok(())
    }

    /// Pause a cron job.
    pub async fn pause_job(&self, id: &str) -> Result<(), CronError> {
        self.refresh().await;
        let mut guard = self.jobs.lock().await;
        let job = guard
            .get_mut(id)
            .ok_or_else(|| CronError::JobNotFound(id.to_string()))?;

        if job.status == JobStatus::Paused {
            return Err(CronError::JobPaused(id.to_string()));
        }
        if job.status == JobStatus::Completed {
            return Err(CronError::JobCompleted(id.to_string()));
        }

        job.status = JobStatus::Paused;
        let job = job.clone();
        drop(guard);

        // Persist the change
        self.persistence
            .save_job(&job)
            .await
            .map_err(|e| CronError::Persistence(e.to_string()))?;

        tracing::info!("Paused cron job '{}'", id);
        Ok(())
    }

    /// Resume a paused cron job.
    pub async fn resume_job(&self, id: &str) -> Result<(), CronError> {
        self.refresh().await;
        let mut guard = self.jobs.lock().await;
        let job = guard
            .get_mut(id)
            .ok_or_else(|| CronError::JobNotFound(id.to_string()))?;

        if job.status != JobStatus::Paused {
            return Err(CronError::Scheduler(format!(
                "Job '{}' is not paused (status: {})",
                id, job.status
            )));
        }

        job.status = JobStatus::Active;
        job.next_run = job.compute_next_run(Utc::now());
        let job = job.clone();
        drop(guard);

        // Persist the change
        self.persistence
            .save_job(&job)
            .await
            .map_err(|e| CronError::Persistence(e.to_string()))?;

        tracing::info!("Resumed cron job '{}'", id);
        Ok(())
    }

    /// Remove a cron job.
    pub async fn remove_job(&self, id: &str) -> Result<(), CronError> {
        self.refresh().await;
        let mut guard = self.jobs.lock().await;
        if guard.remove(id).is_none() {
            return Err(CronError::JobNotFound(id.to_string()));
        }
        drop(guard);

        // Delete from persistence
        self.persistence
            .delete_job(id)
            .await
            .map_err(|e| CronError::Persistence(e.to_string()))?;

        tracing::info!("Removed cron job '{}'", id);
        Ok(())
    }

    /// Manually trigger a cron job to run immediately.
    ///
    /// The job is executed regardless of its schedule or status (except
    /// Completed jobs). The run count is not incremented for manual triggers.
    pub async fn run_job(&self, id: &str) -> Result<AgentResult, CronError> {
        let job = self
            .get_job(id)
            .await
            .ok_or_else(|| CronError::JobNotFound(id.to_string()))?;

        if job.status == JobStatus::Completed {
            return Err(CronError::JobCompleted(id.to_string()));
        }

        tracing::info!("Manually triggering cron job '{}'", id);
        let outcome = self.runner.run_job(&job).await;
        match &outcome {
            Ok(result) => Self::emit_completion(&self.completion_tx, &job, "manual", Ok(result)),
            Err(e) => {
                Self::emit_completion(&self.completion_tx, &job, "manual", Err(e.to_string()))
            }
        }

        // Record the run, failed or not; a manual run does not count against `repeat`.
        if let Some(mut job) = self.get_job(id).await {
            job.last_run = Some(Utc::now());
            job.last_error = run_failure(&outcome);
            if job.status == JobStatus::Failed && job.last_error.is_none() {
                job.status = JobStatus::Active;
            }
            self.persistence
                .save_job(&job)
                .await
                .map_err(|e| CronError::Persistence(e.to_string()))?;
            self.jobs.lock().await.insert(job.id.clone(), job);
        }

        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use tempfile::tempdir;

    use crate::cli_support::cron_scheduler_for_data_dir;
    use crate::job::CronJob;

    fn make_test_scheduler() -> CronScheduler {
        let dir = tempdir().expect("tempdir");
        cron_scheduler_for_data_dir(dir.path().to_path_buf())
    }

    #[tokio::test]
    async fn test_create_job_validates() {
        let mut job = CronJob::new("", "");
        job.prompt = "".to_string();
        // Validation should fail for empty schedule
        assert!(job.validate().is_err());
    }

    #[tokio::test]
    async fn test_job_status_active_by_default() {
        let job = CronJob::new("* * * * *", "test");
        assert_eq!(job.status, JobStatus::Active);
    }

    #[tokio::test]
    async fn test_scheduler_create_job_roundtrip() {
        let sched = make_test_scheduler();
        let job = CronJob::new("0 * * * *", "hello");
        let id = sched.create_job(job).await.expect("create");
        let loaded = sched.get_job(&id).await.expect("get");
        assert_eq!(loaded.prompt, "hello");
        assert_eq!(sched.list_jobs().await.len(), 1);
    }
}
