//! Log viewing endpoint.

use axum::extract::{Query, State};
use axum::Json;
use serde::Deserialize;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use super::types::LogsResponse;
use crate::{HttpError, HttpServerState};

#[derive(Debug, Deserialize)]
pub struct LogParams {
    #[serde(default = "default_file")]
    pub file: String,
    #[serde(default = "default_lines")]
    pub lines: usize,
    #[serde(default)]
    pub level: Option<String>,
    #[serde(default)]
    pub component: Option<String>,
}

fn default_file() -> String {
    "agent".to_string()
}
fn default_lines() -> usize {
    100
}

/// GET /api/logs
pub async fn get_logs(
    State(state): State<HttpServerState>,
    Query(params): Query<LogParams>,
) -> Result<Json<LogsResponse>, HttpError> {
    let Some(log_file) = log_path(&state.hermes_home, &params.file) else {
        return Err(HttpError {
            status: axum::http::StatusCode::BAD_REQUEST,
            message: "file must be a log name, without `/` or `..`".to_string(),
        });
    };

    let lines = if log_file.exists() {
        read_tail(
            &log_file,
            params.lines,
            params.level.as_deref(),
            params.component.as_deref(),
        )
    } else {
        vec![]
    };

    Ok(Json(LogsResponse {
        file: params.file,
        lines,
    }))
}

/// `$home/logs/<name>.log`, or `None` for a name that leaves that directory.
fn log_path(home: &Path, name: &str) -> Option<PathBuf> {
    if name.contains('/') || name.contains("..") {
        return None;
    }
    Some(home.join("logs").join(format!("{name}.log")))
}

/// Read the last N lines from a file, optionally filtering by level/component.
fn read_tail(
    path: &Path,
    max_lines: usize,
    level: Option<&str>,
    component: Option<&str>,
) -> Vec<String> {
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return vec![],
    };

    let reader = BufReader::new(file);
    let all_lines: Vec<String> = reader.lines().map_while(Result::ok).collect();

    let filtered: Vec<String> = all_lines
        .into_iter()
        .filter(|line| {
            if let Some(lvl) = level {
                if lvl != "ALL" {
                    let upper = line.to_uppercase();
                    if !upper.contains(lvl) {
                        return false;
                    }
                }
            }
            if let Some(comp) = component {
                if comp != "all" && !line.to_lowercase().contains(comp) {
                    return false;
                }
            }
            true
        })
        .collect();

    // Return last N lines
    let start = filtered.len().saturating_sub(max_lines);
    filtered[start..].to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_name_cannot_leave_the_log_directory() {
        let home = Path::new("home");
        for name in ["../../x", "/etc/x", "a/b", ".."] {
            assert_eq!(log_path(home, name), None, "{name}");
        }
        assert_eq!(
            log_path(home, "agent"),
            Some(home.join("logs").join("agent.log"))
        );
    }
}
