//! Telemetry bootstrap and in-process metrics registry.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use tracing_subscriber::fmt::writer::BoxMakeWriter;
use tracing_subscriber::prelude::*;
use tracing_subscriber::Registry;

#[cfg(feature = "otlp")]
mod otlp;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetryConfig {
    pub level: String,
    pub json: bool,
    pub service_name: String,
    /// OTLP HTTP traces URL base (`http://host:4318`) or full path (`.../v1/traces`).
    /// Active when crate is built with `--features otlp`.
    pub otlp_endpoint: Option<String>,
    /// Append log lines to this file instead of stdout. Interactive terminal
    /// UIs need it: stdout lines would be drawn over the screen.
    #[serde(default)]
    pub log_file: Option<PathBuf>,
    /// Size limit of `log_file` and the number of its old copies.
    #[serde(default)]
    pub log_limit: LogLimit,
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            level: "info".to_string(),
            json: false,
            service_name: "hermes".to_string(),
            otlp_endpoint: None,
            log_file: None,
            log_limit: LogLimit::default(),
        }
    }
}

/// Build [`TelemetryConfig`] from environment and call [`init_telemetry`].
///
/// Honors `RUST_LOG` / `HERMES_LOG_JSON` / `HERMES_OTLP_ENDPOINT` like the CLI and HTTP binaries.
pub fn init_telemetry_from_env(service_name: impl Into<String>, default_level: impl AsRef<str>) {
    init_telemetry_from_env_to(service_name, default_level, None, LogLimit::default());
}

/// [`init_telemetry_from_env`] with an optional log file in place of stdout.
pub fn init_telemetry_from_env_to(
    service_name: impl Into<String>,
    default_level: impl AsRef<str>,
    log_file: Option<PathBuf>,
    log_limit: LogLimit,
) {
    let level = tracing_subscriber::EnvFilter::try_from_default_env()
        .map(|f| f.to_string())
        .unwrap_or_else(|_| default_level.as_ref().to_string());
    let cfg = TelemetryConfig {
        level,
        json: std::env::var("HERMES_LOG_JSON").ok().as_deref() == Some("1"),
        service_name: service_name.into(),
        otlp_endpoint: std::env::var("HERMES_OTLP_ENDPOINT").ok(),
        log_file,
        log_limit,
    };
    init_telemetry(&cfg);
}

/// Size limit of one log file and the number of its old copies: `hermes.log.1` is
/// the newest copy. The default is 5 MB and 3 copies, as in the Python Hermes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogLimit {
    pub max_bytes: u64,
    pub copies: u32,
}

impl LogLimit {
    /// The limit from the `logging.max_size_mb` and `logging.backup_count` keys.
    pub fn from_mb(max_size_mb: u64, copies: u32) -> Self {
        Self {
            max_bytes: max_size_mb.saturating_mul(1024 * 1024),
            copies,
        }
    }
}

impl Default for LogLimit {
    fn default() -> Self {
        Self::from_mb(5, 3)
    }
}

/// Open a log file for append. The file is readable only by its owner: the log
/// holds the full text of each action.
pub fn open_log(path: &Path) -> std::io::Result<File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut options = std::fs::OpenOptions::new();
    // `read`: Windows cannot lock a file that is open only for append.
    options.create(true).read(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(path)?;
    // A file made by an older version can be open to other users. A file of another
    // owner refuses the change: the log stays in use, with the mode that its owner set.
    #[cfg(unix)]
    let _ = file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600));
    Ok(file)
}

fn copy_path(path: &Path, number: u32) -> PathBuf {
    let mut name = path.to_path_buf().into_os_string();
    name.push(format!(".{number}"));
    name.into()
}

/// `path` becomes the copy `.1`, each old copy moves one number up, the oldest is lost.
fn rotate(path: &Path, copies: u32) -> std::io::Result<()> {
    if copies == 0 {
        return std::fs::remove_file(path);
    }
    for number in (1..copies).rev() {
        // A copy that does not exist yet is not an error.
        let _ = std::fs::rename(copy_path(path, number), copy_path(path, number + 1));
    }
    std::fs::rename(path, copy_path(path, 1))
}

/// Rotate a log that another program writes (the output of a child process) when
/// it is larger than the limit. Call it before that program starts.
pub fn rotate_log_if_full(path: &Path, limit: LogLimit) -> std::io::Result<()> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.len() > limit.max_bytes => rotate(path, limit.copies),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// A log file with a size limit that several hermes processes can share.
///
/// Each line opens the file again, so no process keeps writing to a file that
/// another process has renamed.
struct RotatingLog {
    path: PathBuf,
    limit: LogLimit,
}

impl RotatingLog {
    fn open(&self) -> std::io::Result<File> {
        open_log(&self.path)
    }

    /// An empty file takes a line of any length.
    fn is_full_for(&self, line_len: usize) -> bool {
        std::fs::metadata(&self.path)
            .is_ok_and(|meta| meta.len() > 0 && meta.len() + line_len as u64 > self.limit.max_bytes)
    }

    /// The file for a line of this length, after a rotation if the line does not fit.
    fn file_for(&self, line_len: usize) -> std::io::Result<File> {
        let file = self.open()?;
        if !self.is_full_for(line_len) {
            return Ok(file);
        }
        // The lock is on the log itself. Two processes can rotate at once only if
        // a full file arrives while one of them waits here; a separate lock file would close that gap.
        file.lock()?;
        // Another process may have rotated the log during the wait.
        if self.is_full_for(line_len) {
            rotate(&self.path, self.limit.copies)?;
        }
        self.open()
    }
}

impl Write for &RotatingLog {
    fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
        self.file_for(line.len())?.write_all(line)?;
        Ok(line.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Writer for the fmt layer: the configured log file, else stdout.
fn log_writer(config: &TelemetryConfig) -> (BoxMakeWriter, bool) {
    let Some(path) = &config.log_file else {
        return (BoxMakeWriter::new(std::io::stdout), true);
    };
    let log = RotatingLog {
        path: path.clone(),
        limit: config.log_limit,
    };
    match log.open() {
        Ok(_) => (BoxMakeWriter::new(Arc::new(log)), false),
        Err(error) => {
            // Printed before any screen is drawn, so it stays readable.
            eprintln!(
                "hermes-telemetry: cannot open {}: {error}; logging is off",
                path.display()
            );
            (BoxMakeWriter::new(std::io::sink), false)
        }
    }
}

pub fn init_telemetry(config: &TelemetryConfig) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(config.level.clone()));

    #[cfg(feature = "otlp")]
    let reg = {
        use tracing_subscriber::layer::Identity;
        let otel: Box<dyn tracing_subscriber::layer::Layer<Registry> + Send + Sync> = match config
            .otlp_endpoint
            .as_deref()
        {
            Some(ep) if !ep.is_empty() => match otlp::build_otel_layer(&config.service_name, ep) {
                Ok(layer) => Box::new(layer),
                Err(e) => {
                    eprintln!("hermes-telemetry: OTLP init failed: {}", e);
                    Box::new(Identity::default())
                }
            },
            _ => Box::new(Identity::default()),
        };
        Registry::default().with(otel)
    };

    #[cfg(not(feature = "otlp"))]
    let reg = {
        if config.otlp_endpoint.is_some() {
            eprintln!(
                "hermes-telemetry: OTLP endpoint is set but this build lacks the `otlp` feature; rebuild with `--features otlp`."
            );
        }
        Registry::default()
    };

    let (writer, ansi) = log_writer(config);
    let fmt_base = tracing_subscriber::fmt::layer()
        .with_target(false)
        .with_ansi(ansi)
        .with_writer(writer);
    let _ = if config.json {
        reg.with(filter).with(fmt_base.json()).try_init()
    } else {
        reg.with(filter).with(fmt_base).try_init()
    };
}

#[derive(Default)]
pub struct MetricsRegistry {
    pub llm_requests_total: AtomicU64,
    pub tool_calls_total: AtomicU64,
    pub tool_time_ms_total: AtomicU64,
    pub errors_total: AtomicU64,
    pub http_requests_total: AtomicU64,
    pub http_rejects_total: AtomicU64,
    pub prompt_cache_hits: AtomicU64,
    pub prompt_cache_misses: AtomicU64,
}

pub static METRICS: Lazy<MetricsRegistry> = Lazy::new(MetricsRegistry::default);

pub fn record_llm_request() {
    METRICS.llm_requests_total.fetch_add(1, Ordering::Relaxed);
}

pub fn record_tool_call(duration: Duration) {
    METRICS.tool_calls_total.fetch_add(1, Ordering::Relaxed);
    METRICS
        .tool_time_ms_total
        .fetch_add(duration.as_millis() as u64, Ordering::Relaxed);
}

pub fn record_error() {
    METRICS.errors_total.fetch_add(1, Ordering::Relaxed);
}

pub fn record_http_request() {
    METRICS.http_requests_total.fetch_add(1, Ordering::Relaxed);
}

pub fn record_http_reject() {
    METRICS.http_rejects_total.fetch_add(1, Ordering::Relaxed);
}

pub fn record_prompt_cache_hit() {
    METRICS.prompt_cache_hits.fetch_add(1, Ordering::Relaxed);
}

pub fn record_prompt_cache_miss() {
    METRICS.prompt_cache_misses.fetch_add(1, Ordering::Relaxed);
}

#[derive(Debug, Clone, Serialize)]
pub struct MetricsSnapshot {
    pub llm_requests_total: u64,
    pub tool_calls_total: u64,
    pub tool_time_ms_total: u64,
    pub errors_total: u64,
    pub http_requests_total: u64,
    pub http_rejects_total: u64,
    pub prompt_cache_hits: u64,
    pub prompt_cache_misses: u64,
}

pub fn snapshot() -> MetricsSnapshot {
    MetricsSnapshot {
        llm_requests_total: METRICS.llm_requests_total.load(Ordering::Relaxed),
        tool_calls_total: METRICS.tool_calls_total.load(Ordering::Relaxed),
        tool_time_ms_total: METRICS.tool_time_ms_total.load(Ordering::Relaxed),
        errors_total: METRICS.errors_total.load(Ordering::Relaxed),
        http_requests_total: METRICS.http_requests_total.load(Ordering::Relaxed),
        http_rejects_total: METRICS.http_rejects_total.load(Ordering::Relaxed),
        prompt_cache_hits: METRICS.prompt_cache_hits.load(Ordering::Relaxed),
        prompt_cache_misses: METRICS.prompt_cache_misses.load(Ordering::Relaxed),
    }
}

/// OpenMetrics/Prometheus text exposition for scraping (no external `prometheus` crate).
pub fn prometheus_text() -> String {
    let s = snapshot();
    let mut out = String::new();
    use std::fmt::Write;
    let _ = writeln!(
        &mut out,
        "# HELP hermes_llm_requests_total Completed LLM round-trips observed by Hermes."
    );
    let _ = writeln!(&mut out, "# TYPE hermes_llm_requests_total counter");
    let _ = writeln!(
        &mut out,
        "hermes_llm_requests_total {}",
        s.llm_requests_total
    );
    let _ = writeln!(
        &mut out,
        "# HELP hermes_tool_calls_total Tool invocations observed by Hermes."
    );
    let _ = writeln!(&mut out, "# TYPE hermes_tool_calls_total counter");
    let _ = writeln!(&mut out, "hermes_tool_calls_total {}", s.tool_calls_total);
    let _ = writeln!(
        &mut out,
        "# HELP hermes_tool_time_ms_total Wall time spent in tools (milliseconds)."
    );
    let _ = writeln!(&mut out, "# TYPE hermes_tool_time_ms_total counter");
    let _ = writeln!(
        &mut out,
        "hermes_tool_time_ms_total {}",
        s.tool_time_ms_total
    );
    let _ = writeln!(
        &mut out,
        "# HELP hermes_errors_total Errors recorded by Hermes telemetry."
    );
    let _ = writeln!(&mut out, "# TYPE hermes_errors_total counter");
    let _ = writeln!(&mut out, "hermes_errors_total {}", s.errors_total);
    let _ = writeln!(
        &mut out,
        "# HELP hermes_http_requests_total HTTP API requests handled (hermes-server)."
    );
    let _ = writeln!(&mut out, "# TYPE hermes_http_requests_total counter");
    let _ = writeln!(
        &mut out,
        "hermes_http_requests_total {}",
        s.http_requests_total
    );
    let _ = writeln!(
        &mut out,
        "# HELP hermes_http_rejects_total HTTP requests rejected (auth / IP / rate limit)."
    );
    let _ = writeln!(&mut out, "# TYPE hermes_http_rejects_total counter");
    let _ = writeln!(
        &mut out,
        "hermes_http_rejects_total {}",
        s.http_rejects_total
    );
    let _ = writeln!(
        &mut out,
        "# HELP hermes_prompt_cache_hits Prompt cache hits (system prompt unchanged)."
    );
    let _ = writeln!(&mut out, "# TYPE hermes_prompt_cache_hits counter");
    let _ = writeln!(&mut out, "hermes_prompt_cache_hits {}", s.prompt_cache_hits);
    let _ = writeln!(
        &mut out,
        "# HELP hermes_prompt_cache_misses Prompt cache misses (system prompt rebuilt)."
    );
    let _ = writeln!(&mut out, "# TYPE hermes_prompt_cache_misses counter");
    let _ = writeln!(
        &mut out,
        "hermes_prompt_cache_misses {}",
        s.prompt_cache_misses
    );
    out
}

#[cfg(test)]
mod tests {
    use tracing_subscriber::fmt::MakeWriter;

    use super::*;

    #[test]
    fn log_file_is_cut_at_5_mb_and_keeps_3_old_copies() {
        const MB: usize = 1024 * 1024;
        let dir = tempfile::tempdir().expect("tempdir");
        let config = TelemetryConfig {
            log_file: Some(dir.path().join("logs").join("hermes.log")),
            ..TelemetryConfig::default()
        };
        // Two open hermes windows write to the same log in turn.
        let windows = [log_writer(&config).0, log_writer(&config).0];
        for n in 0..24 {
            let line = format!("{n:02}{}\n", "x".repeat(MB - 3));
            windows[n % 2]
                .make_writer()
                .write_all(line.as_bytes())
                .expect("write a log line");
        }

        let mut files: Vec<(String, usize, String)> = std::fs::read_dir(dir.path().join("logs"))
            .expect("log folder")
            .map(|entry| {
                let entry = entry.expect("log file");
                let text = std::fs::read_to_string(entry.path()).expect("log text");
                let name = entry.file_name().to_string_lossy().into_owned();
                (name, text.len() / MB, text[..2].to_string())
            })
            .collect();
        files.sort();

        // Name, size in MB, number of the first line. Lines 0-4 are gone.
        let expected = [
            ("hermes.log", 4, "20"),
            ("hermes.log.1", 5, "15"),
            ("hermes.log.2", 5, "10"),
            ("hermes.log.3", 5, "05"),
        ];
        assert_eq!(
            files,
            expected.map(|(name, size, first)| (name.to_string(), size, first.to_string()))
        );
    }

    /// Names and texts of the files in `dir`, sorted by name.
    fn files_of(dir: &std::path::Path) -> Vec<(String, String)> {
        let mut files: Vec<(String, String)> = std::fs::read_dir(dir)
            .expect("log folder")
            .map(|entry| {
                let entry = entry.expect("log file");
                let text = std::fs::read_to_string(entry.path()).expect("log text");
                (entry.file_name().to_string_lossy().into_owned(), text)
            })
            .collect();
        files.sort();
        files
    }

    #[test]
    fn log_file_follows_the_limit_of_the_config() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = TelemetryConfig {
            log_file: Some(dir.path().join("hermes.log")),
            log_limit: LogLimit {
                max_bytes: 1024,
                copies: 2,
            },
            ..TelemetryConfig::default()
        };
        let writer = log_writer(&config).0;
        // 10 lines of 400 bytes: 2 lines fit into 1 KB.
        for n in 0..10 {
            let line = format!("{n:02}{}x\n", "ж".repeat(198));
            writer
                .make_writer()
                .write_all(line.as_bytes())
                .expect("write a log line");
        }

        let firsts: Vec<(String, String)> = files_of(dir.path())
            .into_iter()
            .map(|(name, text)| (name, text[..2].to_string()))
            .collect();
        // Lines 0-3 are gone: there is no copy `.3`.
        let expected = [
            ("hermes.log", "08"),
            ("hermes.log.1", "06"),
            ("hermes.log.2", "04"),
        ];
        assert_eq!(
            firsts,
            expected.map(|(name, first)| (name.to_string(), first.to_string()))
        );
    }

    #[test]
    fn a_line_longer_than_the_limit_goes_whole_into_an_empty_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = TelemetryConfig {
            log_file: Some(dir.path().join("hermes.log")),
            log_limit: LogLimit {
                max_bytes: 1024,
                copies: 2,
            },
            ..TelemetryConfig::default()
        };
        let writer = log_writer(&config).0;
        let long = format!("{}\n", "x".repeat(5000));
        for line in ["short\n", long.as_str()] {
            writer
                .make_writer()
                .write_all(line.as_bytes())
                .expect("write a log line");
        }

        assert_eq!(
            files_of(dir.path()),
            [
                ("hermes.log".to_string(), long.clone()),
                ("hermes.log.1".to_string(), "short\n".to_string()),
            ]
        );
    }

    #[test]
    fn a_full_file_of_another_writer_becomes_a_copy() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("gateway-autostart.log");
        let limit = LogLimit {
            max_bytes: 10,
            copies: 1,
        };

        std::fs::write(&path, "small").expect("write");
        rotate_log_if_full(&path, limit).expect("rotate");
        assert_eq!(
            files_of(dir.path()),
            [("gateway-autostart.log".to_string(), "small".to_string())]
        );

        for text in ["first run, 10+ bytes", "second run, 10+ bytes"] {
            std::fs::write(&path, text).expect("write");
            rotate_log_if_full(&path, limit).expect("rotate");
        }
        // One copy: the first run is gone.
        assert_eq!(
            files_of(dir.path()),
            [(
                "gateway-autostart.log.1".to_string(),
                "second run, 10+ bytes".to_string()
            )]
        );
        // A file that does not exist is not an error.
        rotate_log_if_full(&path, limit).expect("no file");
    }

    #[test]
    fn the_limit_in_megabytes_of_the_config_is_a_limit_in_bytes() {
        assert_eq!(LogLimit::default(), LogLimit::from_mb(5, 3));
        assert_eq!(LogLimit::from_mb(2, 1).max_bytes, 2 * 1024 * 1024);
    }

    #[cfg(unix)]
    #[test]
    fn a_log_file_is_readable_only_by_its_owner() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let mode = |path: &Path| {
            std::fs::metadata(path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777
        };

        let new = dir.path().join("new.log");
        open_log(&new).expect("open a new file");
        assert_eq!(mode(&new), 0o600);

        // A file of an older version is open to other users.
        let old = dir.path().join("old.log");
        std::fs::write(&old, "old\n").expect("write");
        std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        open_log(&old).expect("open an old file");
        assert_eq!(mode(&old), 0o600);
        assert_eq!(std::fs::read_to_string(&old).expect("read"), "old\n");
    }

    #[test]
    fn prometheus_text_includes_counters() {
        record_http_request();
        record_llm_request();
        record_http_reject();
        let t = prometheus_text();
        assert!(t.contains("hermes_http_requests_total"));
        assert!(t.contains("hermes_llm_requests_total"));
        assert!(t.contains("hermes_http_rejects_total"));
    }
}
