//! ACP server (JSON-RPC over stdin/stdout).
//!
//! Full implementation with:
//! - Agent capabilities declaration
//! - Session state machine (create/resume/complete/cancel)
//! - Message streaming support
//! - Tool approval callback integration
//! - MCP server config block generation
//! - Progress events (thinking, tool_call, tool_result steps)

use std::future::Future;
use std::sync::Arc;
use std::task::Poll;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::client::AcpClient;
use crate::events::{AcpEventKind, EventSink};
use crate::handler::AcpHandler;
use crate::permissions::PermissionStore;
use crate::protocol::{AcpMethod, AcpRequest, AcpResponse};
use crate::session::SessionManager;

/// ACP JSON-RPC server with full protocol support.
pub struct AcpServer {
    handler: Arc<dyn AcpHandler>,
    event_sink: Arc<EventSink>,
    session_manager: Arc<SessionManager>,
    permission_store: Arc<PermissionStore>,
    client: AcpClient,
}

impl AcpServer {
    pub fn new(handler: Arc<dyn AcpHandler>) -> Self {
        Self::with_components(
            handler,
            Arc::new(SessionManager::new()),
            Arc::new(EventSink::default()),
            Arc::new(PermissionStore::new()),
        )
    }

    /// Create a server with shared session manager and event sink.
    pub fn with_components(
        handler: Arc<dyn AcpHandler>,
        session_manager: Arc<SessionManager>,
        event_sink: Arc<EventSink>,
        permission_store: Arc<PermissionStore>,
    ) -> Self {
        Self {
            handler,
            event_sink,
            session_manager,
            permission_store,
            client: AcpClient::default(),
        }
    }

    /// The handle that sends requests to the editor of this connection.
    pub fn with_client(mut self, client: AcpClient) -> Self {
        self.client = client;
        self
    }

    /// Get a reference to the event sink.
    pub fn event_sink(&self) -> &Arc<EventSink> {
        &self.event_sink
    }

    /// Get a reference to the session manager.
    pub fn session_manager(&self) -> &Arc<SessionManager> {
        &self.session_manager
    }

    /// Get a reference to the permission store.
    pub fn permission_store(&self) -> &Arc<PermissionStore> {
        &self.permission_store
    }

    /// Run the server, reading JSON-RPC requests from stdin and writing
    /// responses to stdout.
    pub async fn run(&self) -> Result<(), Box<dyn std::error::Error>> {
        tracing::info!("ACP server started, listening on stdin");
        self.run_on(tokio::io::stdin(), tokio::io::stdout()).await
    }

    /// Run the server on a custom pair of reader/writer (for testing or
    /// non-stdio transports).
    ///
    /// A prompt runs beside the loop, so `session/cancel` and the answers of the
    /// editor are read while it works.
    pub async fn run_on<R, W>(
        &self,
        reader: R,
        mut writer: W,
    ) -> Result<(), Box<dyn std::error::Error>>
    where
        R: tokio::io::AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let mut lines = BufReader::new(reader).lines();
        let (out, mut requests) = mpsc::unbounded_channel::<Value>();
        self.client.attach(out);
        let mut prompts: JoinSet<AcpResponse> = JoinSet::new();
        let mut open = true;

        while open || !prompts.is_empty() {
            tokio::select! {
                line = lines.next_line(), if open => {
                    let Some(line) = line? else {
                        // Nobody can answer a waiting request any more.
                        self.client.close();
                        open = false;
                        continue;
                    };
                    let line = line.trim();
                    if line.is_empty() {
                        continue;
                    }
                    let request = match serde_json::from_str::<Value>(line) {
                        // The answer of the editor to a request of this server.
                        Ok(message) if message.get("method").is_none()
                            && (message.get("result").is_some()
                                || message.get("error").is_some()) =>
                        {
                            self.client.resolve(&message);
                            continue;
                        }
                        Ok(message) => serde_json::from_value::<AcpRequest>(message),
                        Err(e) => Err(e),
                    };
                    let request = match request {
                        Ok(request) => request,
                        Err(e) => {
                            let error =
                                AcpResponse::error(None, -32700, format!("Parse error: {}", e));
                            write_line(&mut writer, &error).await?;
                            continue;
                        }
                    };
                    if AcpMethod::from(request.method.as_str()) != AcpMethod::Prompt {
                        let response = self.handler.handle_request(request).await;
                        self.answer(&mut writer, &response).await?;
                        continue;
                    }
                    let id = request.id.clone();
                    let handler = self.handler.clone();
                    let mut run = Box::pin(async move { handler.handle_request(request).await });
                    // The first poll registers the turn, so a `session/cancel` right
                    // behind the prompt finds it.
                    match std::future::poll_fn(|cx| Poll::Ready(run.as_mut().poll(cx))).await {
                        Poll::Ready(response) => self.answer(&mut writer, &response).await?,
                        Poll::Pending => {
                            let run = tokio::spawn(run);
                            prompts.spawn(async move {
                                run.await.unwrap_or_else(|e| {
                                    AcpResponse::error(id, -32603, format!("The prompt failed: {e}"))
                                })
                            });
                        }
                    }
                }
                Some(request) = requests.recv() => write_line(&mut writer, &request).await?,
                Some(done) = prompts.join_next() => {
                    let response = done.unwrap_or_else(|e| {
                        AcpResponse::error(None, -32603, format!("The prompt failed: {e}"))
                    });
                    self.answer(&mut writer, &response).await?;
                }
            }
        }

        Ok(())
    }

    /// The updates of a request go out before its response.
    async fn answer(
        &self,
        writer: &mut (impl AsyncWrite + Unpin),
        response: &AcpResponse,
    ) -> Result<(), Box<dyn std::error::Error>> {
        for event in self.event_sink.drain_all() {
            let mut params = serde_json::to_value(&event)?;
            // The shape of the protocol beside the fields of this server.
            if let (AcpEventKind::MessageComplete, Some(text)) = (&event.kind, &event.text) {
                params["sessionId"] = json!(event.session_id);
                params["update"] = json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": text},
                });
            }
            let notification = json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": params,
            });
            write_line(writer, &notification).await?;
        }
        write_line(writer, response).await
    }
}

async fn write_line(
    writer: &mut (impl AsyncWrite + Unpin),
    message: &impl serde::Serialize,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    writer.write_all(&line).await?;
    writer.flush().await?;
    Ok(())
}

/// Generate an MCP server config block for embedding in an ACP session.
///
/// This creates a stdio-based MCP server entry that points to the hermes
/// binary, suitable for inclusion in the ACP session's `mcp_servers` list.
pub fn generate_mcp_server_config(hermes_binary: &str) -> serde_json::Value {
    serde_json::json!({
        "hermes": {
            "command": hermes_binary,
            "args": ["mcp", "serve"],
            "env": {}
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handler::{HermesAcpHandler, PromptReply, PromptRunner, PromptTurn};

    /// Asks the editor, then answers; the prompt "wait" runs until it is cancelled.
    struct FakeAgent(AcpClient);

    #[async_trait::async_trait]
    impl PromptRunner for FakeAgent {
        async fn run(&self, turn: PromptTurn) -> Result<PromptReply, String> {
            let answer = if turn.text == "wait" {
                turn.cancel.cancelled().await;
                String::new()
            } else {
                let allowed = self
                    .0
                    .request("session/request_permission", json!({}))
                    .await;
                format!("answer to {}: {}", turn.text, allowed.unwrap_or_default())
            };
            Ok(PromptReply {
                answer,
                history: turn.history,
            })
        }
    }

    #[tokio::test]
    async fn a_session_prompt_runs_the_agent_asks_the_editor_and_stops_on_cancel() {
        let client = AcpClient::default();
        let sessions = Arc::new(SessionManager::new());
        let events = Arc::new(EventSink::default());
        let permissions = Arc::new(PermissionStore::new());
        let handler = HermesAcpHandler::new(sessions.clone(), events.clone(), permissions.clone())
            .with_runner(Arc::new(FakeAgent(client.clone())));
        let server = AcpServer::with_components(Arc::new(handler), sessions, events, permissions)
            .with_client(client);
        let (editor, agent) = tokio::io::duplex(64 * 1024);
        let (agent_in, agent_out) = tokio::io::split(agent);
        let (editor_in, mut editor_out) = tokio::io::split(editor);
        let mut lines = BufReader::new(editor_in).lines();

        let script = async {
            macro_rules! send {
                ($($message:tt)+) => {
                    write_line(&mut editor_out, &json!($($message)+)).await.unwrap()
                };
            }
            macro_rules! read {
                () => {
                    serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap())
                        .unwrap()
                };
            }

            send!({"jsonrpc": "2.0", "id": 1, "method": "session/new", "params": {"cwd": "."}});
            let session = read!()["result"]["sessionId"].clone();
            send!({"jsonrpc": "2.0", "id": 2, "method": "session/prompt", "params": {
                "sessionId": session, "prompt": [{"type": "text", "text": "hi"}]}});
            let asked = read!();
            assert_eq!(asked["method"], "session/request_permission");
            send!({"jsonrpc": "2.0", "id": asked["id"], "result": "yes"});
            let update = read!();
            assert_eq!(
                update["params"]["update"]["content"]["text"],
                "answer to hi: \"yes\""
            );
            let done = read!();
            assert_eq!(
                (&done["id"], &done["result"]["stopReason"]),
                (&json!(2), &json!("end_turn"))
            );

            send!({"jsonrpc": "2.0", "id": 3, "method": "session/prompt", "params": {
                "sessionId": session, "text": "wait"}});
            send!({"jsonrpc": "2.0", "id": 4, "method": "session/cancel", "params": {
                "sessionId": session}});
            assert_eq!(read!()["id"], 4);
            let done = read!();
            assert_eq!(
                (&done["id"], &done["result"]["stopReason"]),
                (&json!(3), &json!("cancelled"))
            );
            editor_out.shutdown().await.unwrap();
        };

        let (served, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(server.run_on(agent_in, agent_out), script)
        })
        .await
        .expect("the server or the editor waits for ever");
        served.unwrap();
    }
}
