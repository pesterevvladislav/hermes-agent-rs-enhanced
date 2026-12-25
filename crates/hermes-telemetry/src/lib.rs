//! Telemetry bootstrap and in-process metrics registry.

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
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
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            level: "info".to_string(),
            json: false,
            service_name: "hermes".to_string(),
            otlp_endpoint: None,
            log_file: None,
        }
    }
}

/// Build [`TelemetryConfig`] from environment and call [`init_telemetry`].
///
/// Honors `RUST_LOG` / `HERMES_LOG_JSON` / `HERMES_OTLP_ENDPOINT` like the CLI and HTTP binaries.
pub fn init_telemetry_from_env(service_name: impl Into<String>, default_level: impl AsRef<str>) {
    init_telemetry_from_env_to(service_name, default_level, None);
}

/// [`init_telemetry_from_env`] with an optional log file in place of stdout.
pub fn init_telemetry_from_env_to(
    service_name: impl Into<String>,
    default_level: impl AsRef<str>,
    log_file: Option<PathBuf>,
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
    };
    init_telemetry(&cfg);
}

/// Size limit of one log file. The Python Hermes has the same limits.
const LOG_MAX_BYTES: u64 = 5 * 1024 * 1024;
/// Number of old copies: `hermes.log.1` is the newest, `hermes.log.3` the oldest.
const LOG_COPIES: u32 = 3;

/// A log file with a size limit that several hermes processes can share.
///
/// Each line opens the file again, so no process keeps writing to a file that
/// another process has renamed.
struct RotatingLog {
    path: PathBuf,
}

impl RotatingLog {
    fn open(&self) -> std::io::Result<File> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // `read`: Windows cannot lock a file that is open only for append.
        std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&self.path)
    }

    fn copy_path(&self, number: u32) -> PathBuf {
        let mut name = self.path.clone().into_os_string();
        name.push(format!(".{number}"));
        name.into()
    }

    /// An empty file takes a line of any length.
    fn is_full_for(&self, line_len: usize) -> bool {
        std::fs::metadata(&self.path)
            .is_ok_and(|meta| meta.len() > 0 && meta.len() + line_len as u64 > LOG_MAX_BYTES)
    }

    /// The file for a line of this length, after a rotation if the line does not fit.
    fn file_for(&self, line_len: usize) -> std::io::Result<File> {
        let file = self.open()?;
        if !self.is_full_for(line_len) {
            return Ok(file);
        }
        // The lock is on the log itself. Two processes can rotate at once only if
        // 5 MB arrive while one of them waits here; a separate lock file would close that gap.
        file.lock()?;
        // Another process may have rotated the log during the wait.
        if self.is_full_for(line_len) {
            for number in (1..LOG_COPIES).rev() {
                // A copy that does not exist yet is not an error.
                let _ = std::fs::rename(self.copy_path(number), self.copy_path(number + 1));
            }
            std::fs::rename(&self.path, self.copy_path(1))?;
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
    let log = RotatingLog { path: path.clone() };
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
