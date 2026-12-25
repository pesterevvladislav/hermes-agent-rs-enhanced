//! MCP Transport Layer
//!
//! Provides transport abstraction for MCP communication:
//! - **StdioTransport**: Communicates via stdin/stdout with a child process (JSON-RPC)
//! - **HttpTransport**: Communicates via HTTP/SSE with a remote MCP server
//! - **HttpSseTransport**: Streamable HTTP (one POST per message, JSON or SSE answer)
//!
//! The transport layer handles:
//! - Stdio framing: one JSON message per line
//! - Connection lifecycle (start, send, receive, close)
//! - Error handling and connection lifecycle

use std::collections::{HashMap, VecDeque};
use std::process::Stdio;

use async_trait::async_trait;
use serde_json::Value;
use tokio::io::AsyncBufReadExt;
use tokio::io::AsyncWriteExt;
use tokio::io::{BufReader, Lines};
use tokio::process::{Child, ChildStdout, Command};
use tracing::{debug, error, info, trace, warn};

use crate::McpError;

fn classify_http_status_error(status: reqwest::StatusCode, body: &str) -> McpError {
    let msg = format!("HTTP error {}: {}", status, body);
    match status.as_u16() {
        401 => McpError::Auth(msg),
        403 => McpError::Forbidden(msg),
        404 => McpError::ResourceNotFound(msg),
        400 | 422 => McpError::InvalidParams(msg),
        501 | 503 => McpError::NotConfigured(msg),
        _ => McpError::ConnectionError(msg),
    }
}

// ---------------------------------------------------------------------------
// McpTransport trait
// ---------------------------------------------------------------------------

/// Transport trait for MCP communication.
///
/// Implementations handle the low-level details of sending and receiving
/// JSON-RPC messages over different transport mechanisms.
#[async_trait]
pub trait McpTransport: Send + Sync {
    /// Start the transport connection.
    async fn start(&mut self) -> Result<(), McpError>;

    /// Send a JSON-RPC message.
    async fn send(&mut self, message: Value) -> Result<(), McpError>;

    /// Receive a JSON-RPC message.
    async fn receive(&mut self) -> Result<Value, McpError>;

    /// Close the transport connection.
    async fn close(&mut self) -> Result<(), McpError>;
}

// ---------------------------------------------------------------------------
// StdioTransport
// ---------------------------------------------------------------------------

/// Transport that communicates via stdin/stdout with a child process.
///
/// Each message is one line of JSON, as the MCP specification requires.
///
/// This is the standard transport for local MCP server processes.
pub struct StdioTransport {
    /// The command to execute.
    command: String,
    /// Arguments for the command.
    args: Vec<String>,
    /// Environment variables for the child process.
    env: HashMap<String, String>,
    /// The child process.
    child: Option<Child>,
    /// Lines of the child's stdout; kept so that buffered input survives between calls.
    stdout: Option<Lines<BufReader<ChildStdout>>>,
    /// Whether the transport has been started.
    started: bool,
}

/// Variables a server process gets from ours. The rest of the environment holds API keys.
fn is_safe_env(key: &str) -> bool {
    matches!(
        key,
        "PATH" | "HOME" | "USER" | "LANG" | "LC_ALL" | "TERM" | "SHELL" | "TMPDIR"
    ) || key.starts_with("XDG_")
}

impl StdioTransport {
    /// Create a new stdio transport for the given command.
    pub fn new(command: impl Into<String>, args: &[String], env: &HashMap<String, String>) -> Self {
        Self {
            command: command.into(),
            args: args.to_vec(),
            env: env.clone(),
            child: None,
            stdout: None,
            started: false,
        }
    }
}

#[async_trait]
impl McpTransport for StdioTransport {
    async fn start(&mut self) -> Result<(), McpError> {
        if self.started {
            return Err(McpError::ConnectionError(
                "Transport already started".to_string(),
            ));
        }

        info!(
            "Starting MCP stdio transport: {} {:?}",
            self.command, self.args
        );

        let mut cmd = Command::new(&self.command);
        cmd.args(&self.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        cmd.env_clear();
        cmd.envs(std::env::vars_os().filter(|(key, _)| key.to_str().is_some_and(is_safe_env)));
        cmd.envs(&self.env);

        let mut child = cmd.spawn().map_err(|e| {
            McpError::ConnectionError(format!("Failed to spawn process '{}': {}", self.command, e))
        })?;

        // An unread stderr pipe fills up and blocks the server.
        if let Some(stderr) = child.stderr.take() {
            let name = self.command.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).split(b'\n');
                while let Ok(Some(line)) = lines.next_segment().await {
                    debug!("MCP server '{name}': {}", String::from_utf8_lossy(&line));
                }
            });
        }
        self.stdout = child
            .stdout
            .take()
            .map(|stdout| BufReader::new(stdout).lines());
        self.child = Some(child);
        self.started = true;

        Ok(())
    }

    async fn send(&mut self, message: Value) -> Result<(), McpError> {
        let child = self
            .child
            .as_mut()
            .ok_or(McpError::ConnectionError("Process not started".to_string()))?;

        let stdin = child
            .stdin
            .as_mut()
            .ok_or(McpError::ConnectionError("stdin not available".to_string()))?;

        let mut body =
            serde_json::to_string(&message).map_err(|e| McpError::Serialization(e.to_string()))?;
        body.push('\n');

        trace!("Sending MCP message: {} bytes", body.len());

        stdin
            .write_all(body.as_bytes())
            .await
            .map_err(|e| McpError::ConnectionError(format!("Write body failed: {}", e)))?;
        stdin
            .flush()
            .await
            .map_err(|e| McpError::ConnectionError(format!("Flush failed: {}", e)))?;

        Ok(())
    }

    async fn receive(&mut self) -> Result<Value, McpError> {
        let stdout = self
            .stdout
            .as_mut()
            .ok_or(McpError::ConnectionError("Process not started".to_string()))?;

        // Cancel safe: a timed out call leaves the buffered input in place.
        loop {
            let line = stdout
                .next_line()
                .await
                .map_err(|e| McpError::ConnectionError(format!("Read failed: {}", e)))?
                .ok_or(McpError::ConnectionClosed)?;
            trace!("Received MCP message: {} bytes", line.len());
            match serde_json::from_str(&line) {
                Ok(value) => return Ok(value),
                Err(_) if line.trim().is_empty() => {}
                Err(e) => warn!("MCP server wrote a line that is not JSON: {e}"),
            }
        }
    }

    async fn close(&mut self) -> Result<(), McpError> {
        self.stdout = None;
        if let Some(mut child) = self.child.take() {
            info!("Shutting down MCP stdio process");
            // Try graceful shutdown first
            match child.kill().await {
                Ok(()) => {
                    // Wait for the process to exit
                    let _ = child.wait().await;
                }
                Err(e) => {
                    error!("Failed to kill MCP process: {}", e);
                }
            }
        }
        self.started = false;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// ServerStdioTransport — server-side stdio (reads own stdin, writes own stdout)
// ---------------------------------------------------------------------------

/// Server-side stdio transport that reads from the process's own stdin
/// and writes to stdout. Used when hermes itself acts as an MCP server
/// (e.g. `hermes mcp serve`).
pub struct ServerStdioTransport {
    started: bool,
    stdin: Lines<BufReader<tokio::io::Stdin>>,
}

impl Default for ServerStdioTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl ServerStdioTransport {
    pub fn new() -> Self {
        Self {
            started: false,
            stdin: BufReader::new(tokio::io::stdin()).lines(),
        }
    }
}

#[async_trait]
impl McpTransport for ServerStdioTransport {
    async fn start(&mut self) -> Result<(), McpError> {
        if self.started {
            return Err(McpError::ConnectionError(
                "Transport already started".to_string(),
            ));
        }
        self.started = true;
        Ok(())
    }

    async fn send(&mut self, message: Value) -> Result<(), McpError> {
        let mut body =
            serde_json::to_string(&message).map_err(|e| McpError::Serialization(e.to_string()))?;
        body.push('\n');

        let mut stdout = tokio::io::stdout();
        stdout
            .write_all(body.as_bytes())
            .await
            .map_err(|e| McpError::ConnectionError(format!("Write body failed: {}", e)))?;
        stdout
            .flush()
            .await
            .map_err(|e| McpError::ConnectionError(format!("Flush failed: {}", e)))?;
        Ok(())
    }

    async fn receive(&mut self) -> Result<Value, McpError> {
        loop {
            let line = self
                .stdin
                .next_line()
                .await
                .map_err(|e| McpError::ConnectionError(format!("Read failed: {}", e)))?
                .ok_or(McpError::ConnectionClosed)?;
            if line.trim().is_empty() {
                continue;
            }
            return serde_json::from_str(&line).map_err(|e| McpError::Protocol {
                code: -32700,
                message: format!("JSON parse error: {}", e),
            });
        }
    }

    async fn close(&mut self) -> Result<(), McpError> {
        self.started = false;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// HttpTransport
// ---------------------------------------------------------------------------

/// Transport that communicates via HTTP with a remote MCP server.
///
/// Uses HTTP POST for sending JSON-RPC messages and receives responses
/// directly. For servers supporting SSE (Server-Sent Events), this
/// transport can also handle streaming responses.
pub struct HttpTransport {
    /// The base URL of the MCP server.
    url: String,
    /// Optional bearer token for authentication.
    auth_token: Option<String>,
    /// HTTP client.
    client: reqwest::Client,
    /// Whether the transport has been started.
    started: bool,
    /// Pending response from the server.
    pending_response: Option<Value>,
}

impl HttpTransport {
    /// Create a new HTTP transport for the given URL.
    pub fn new(url: &str, auth_token: Option<String>) -> Self {
        Self {
            url: url.to_string(),
            auth_token,
            client: reqwest::Client::new(),
            started: false,
            pending_response: None,
        }
    }

    /// Build the full URL for an MCP endpoint.
    fn endpoint_url(&self, path: &str) -> String {
        format!(
            "{}/{}",
            self.url.trim_end_matches('/'),
            path.trim_start_matches('/')
        )
    }

    /// Build a request with optional authentication.
    fn build_request(&self, method: reqwest::Method, url: &str) -> reqwest::RequestBuilder {
        let mut builder = self.client.request(method, url);
        builder = builder.header("Content-Type", "application/json");
        if let Some(ref token) = self.auth_token {
            builder = builder.header("Authorization", format!("Bearer {}", token));
        }
        builder
    }
}

#[async_trait]
impl McpTransport for HttpTransport {
    async fn start(&mut self) -> Result<(), McpError> {
        // For HTTP transport, "starting" means verifying the server is reachable
        if self.started {
            return Err(McpError::ConnectionError(
                "Transport already started".to_string(),
            ));
        }

        // Verify the server is reachable
        let url = self.endpoint_url("/health");
        match self.client.get(&url).send().await {
            Ok(_) => {
                info!("MCP HTTP transport connected to: {}", self.url);
                self.started = true;
                Ok(())
            }
            Err(_) => {
                // Health endpoint may not exist; try the base URL
                let base_url = &self.url;
                match self.client.get(base_url).send().await {
                    Ok(_) => {
                        info!("MCP HTTP transport connected to: {}", self.url);
                        self.started = true;
                        Ok(())
                    }
                    Err(e) => Err(McpError::ConnectionError(format!(
                        "Failed to connect to MCP server at {}: {}",
                        self.url, e
                    ))),
                }
            }
        }
    }

    async fn send(&mut self, message: Value) -> Result<(), McpError> {
        let url = self.endpoint_url("/message");
        let builder = self.build_request(reqwest::Method::POST, &url);
        let response = builder
            .json(&message)
            .send()
            .await
            .map_err(|e| McpError::ConnectionError(format!("HTTP send failed: {}", e)))?;

        let status = response.status();
        if !status.is_success() {
            let body = response
                .text()
                .await
                .unwrap_or_else(|_| "unknown error".to_string());
            return Err(classify_http_status_error(status, &body));
        }

        // Store the response for receive()
        let body = response
            .text()
            .await
            .map_err(|e| McpError::ConnectionError(format!("Failed to read response: {}", e)))?;

        let value: Value = serde_json::from_str(&body).map_err(|e| McpError::Protocol {
            code: -32700,
            message: format!("Invalid JSON response: {}", e),
        })?;

        self.pending_response = Some(value);
        Ok(())
    }

    async fn receive(&mut self) -> Result<Value, McpError> {
        // For HTTP transport, the response is already stored from send()
        match self.pending_response.take() {
            Some(value) => Ok(value),
            None => Err(McpError::ConnectionError(
                "No pending response. Call send() first.".to_string(),
            )),
        }
    }

    async fn close(&mut self) -> Result<(), McpError> {
        info!("Closing MCP HTTP transport");
        self.started = false;
        self.pending_response = None;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// HttpSseTransport
// ---------------------------------------------------------------------------

/// The Streamable HTTP transport of MCP: every message is one POST to the server URL,
/// and the answer is a JSON body or a Server-Sent Events stream.
// The older HTTP+SSE pair of endpoints (2024-11-05) is not spoken here; an
// expired session ends with an error and `/reload_mcp` starts a new one.
pub struct HttpSseTransport {
    /// The MCP endpoint of the server.
    url: String,
    /// Optional bearer token for authentication.
    auth_token: Option<String>,
    /// Extra headers from the config.
    headers: HashMap<String, String>,
    /// HTTP client.
    client: reqwest::Client,
    /// Whether the transport has been started.
    started: bool,
    /// Session id the server gave at `initialize`.
    session_id: Option<String>,
    /// Messages of the last answer that are not read yet.
    inbox: VecDeque<Value>,
}

impl HttpSseTransport {
    /// Create a new Streamable HTTP transport for the given URL.
    pub fn new(url: &str, auth_token: Option<String>) -> Self {
        Self {
            url: url.to_string(),
            auth_token,
            headers: HashMap::new(),
            client: reqwest::Client::new(),
            started: false,
            session_id: None,
            inbox: VecDeque::new(),
        }
    }

    /// Add headers to every request.
    pub fn with_headers(mut self, headers: HashMap<String, String>) -> Self {
        self.headers = headers;
        self
    }

    fn request(&self, message: &Value) -> reqwest::RequestBuilder {
        let mut builder = self
            .client
            .post(&self.url)
            .header("Accept", "application/json, text/event-stream")
            .json(message);
        if let Some(ref token) = self.auth_token {
            builder = builder.bearer_auth(token);
        }
        if let Some(ref session) = self.session_id {
            builder = builder.header("Mcp-Session-Id", session);
        }
        for (name, value) in &self.headers {
            builder = builder.header(name, value);
        }
        builder
    }
}

/// The JSON message of one Server-Sent Event, if it carries one.
fn sse_message(event: &[u8]) -> Option<Value> {
    let data: Vec<&str> = std::str::from_utf8(event)
        .ok()?
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(|data| data.strip_prefix(' ').unwrap_or(data))
        .collect();
    serde_json::from_str(&data.join("\n")).ok()
}

/// Index after the first blank line, the end of a Server-Sent Event.
fn event_end(buffer: &[u8]) -> Option<usize> {
    (0..buffer.len()).find_map(|at| {
        let rest = &buffer[at..];
        if rest.starts_with(b"\n\n") {
            Some(at + 2)
        } else {
            rest.starts_with(b"\n\r\n").then_some(at + 3)
        }
    })
}

#[async_trait]
impl McpTransport for HttpSseTransport {
    async fn start(&mut self) -> Result<(), McpError> {
        if self.started {
            return Err(McpError::ConnectionError(
                "Transport already started".to_string(),
            ));
        }
        // The `initialize` request is the first proof that the server is there.
        self.started = true;
        Ok(())
    }

    async fn send(&mut self, message: Value) -> Result<(), McpError> {
        let mut response = self
            .request(&message)
            .send()
            .await
            .map_err(|e| McpError::ConnectionError(format!("HTTP send failed: {}", e)))?;

        let status = response.status();
        if !status.is_success() {
            let body = response
                .text()
                .await
                .unwrap_or_else(|_| "unknown error".to_string());
            return Err(classify_http_status_error(status, &body));
        }
        if let Some(session) = response
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
        {
            self.session_id = Some(session.to_string());
        }
        // A notification or a reply gets `202 Accepted` with no body.
        let request_id = message
            .get("id")
            .filter(|_| message.get("method").is_some());
        let Some(request_id) = request_id else {
            return Ok(());
        };

        let is_stream = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/event-stream"));
        let read_error = |e| McpError::ConnectionError(format!("Failed to read response: {}", e));
        if !is_stream {
            let body = response.bytes().await.map_err(read_error)?;
            let value = serde_json::from_slice(&body).map_err(|e| McpError::Protocol {
                code: -32700,
                message: format!("Invalid JSON response: {}", e),
            })?;
            self.inbox.push_back(value);
            return Ok(());
        }

        // Stop at the answer: a server may keep the stream open after it.
        let mut buffer = Vec::new();
        loop {
            let chunk = response.chunk().await.map_err(read_error)?;
            let at_end = chunk.is_none();
            buffer.extend_from_slice(&chunk.unwrap_or_default());
            if at_end {
                buffer.extend_from_slice(b"\n\n");
            }
            while let Some(end) = event_end(&buffer) {
                let event: Vec<u8> = buffer.drain(..end).collect();
                let Some(value) = sse_message(&event) else {
                    continue;
                };
                let answered = value.get("method").is_none() && value.get("id") == Some(request_id);
                self.inbox.push_back(value);
                if answered {
                    return Ok(());
                }
            }
            if at_end {
                return Ok(());
            }
        }
    }

    async fn receive(&mut self) -> Result<Value, McpError> {
        self.inbox.pop_front().ok_or_else(|| {
            McpError::ConnectionError("The server ended the stream without an answer".to_string())
        })
    }

    async fn close(&mut self) -> Result<(), McpError> {
        info!("Closing MCP HTTP transport");
        self.started = false;
        self.session_id = None;
        self.inbox.clear();
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_stdio_transport_new() {
        let env = HashMap::new();
        let transport = StdioTransport::new("echo", &[], &env);
        assert_eq!(transport.command, "echo");
        assert!(transport.args.is_empty());
        assert!(!transport.started);
    }

    #[test]
    fn test_http_transport_new() {
        let transport = HttpTransport::new("http://localhost:8080/mcp", None);
        assert_eq!(transport.url, "http://localhost:8080/mcp");
        assert!(transport.auth_token.is_none());
        assert!(!transport.started);
    }

    #[test]
    fn test_http_transport_with_auth() {
        let transport = HttpTransport::new(
            "http://localhost:8080/mcp",
            Some("secret-token".to_string()),
        );
        assert_eq!(transport.auth_token, Some("secret-token".to_string()));
    }

    #[test]
    fn test_endpoint_url() {
        let transport = HttpTransport::new("http://localhost:8080/mcp/", None);
        assert_eq!(
            transport.endpoint_url("/message"),
            "http://localhost:8080/mcp/message"
        );
        assert_eq!(
            transport.endpoint_url("message"),
            "http://localhost:8080/mcp/message"
        );
    }

    #[test]
    fn test_classify_http_status_error_forbidden() {
        let e = classify_http_status_error(reqwest::StatusCode::FORBIDDEN, "no capability");
        assert!(matches!(e, McpError::Forbidden(_)));
    }

    #[test]
    fn test_classify_http_status_error_not_configured() {
        let e =
            classify_http_status_error(reqwest::StatusCode::SERVICE_UNAVAILABLE, "not configured");
        assert!(matches!(e, McpError::NotConfigured(_)));
    }
}
