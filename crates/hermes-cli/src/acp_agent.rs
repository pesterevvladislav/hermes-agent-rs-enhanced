//! `hermes acp start`: the agent behind the ACP server.

use std::sync::Arc;

use async_trait::async_trait;
use hermes_acp::{AcpClient, PromptReply, PromptRunner, PromptTurn};
use hermes_agent::InterruptController;
use hermes_config::GatewayConfig;
use hermes_core::{Message, MessageRole};
use hermes_tools::approval::{ApprovalBackend, ApprovalChoice, ApprovalRequest};
use hermes_tools::ToolRegistry;
use serde_json::{json, Value};

pub struct AcpAgent {
    pub config: GatewayConfig,
    pub model: String,
    pub tools: Arc<ToolRegistry>,
}

#[async_trait]
impl PromptRunner for AcpAgent {
    async fn run(&self, turn: PromptTurn) -> Result<PromptReply, String> {
        // One working folder per process; a second session with another
        // folder moves it. A folder per tool call removes the limit.
        if std::path::Path::new(&turn.cwd).is_dir() {
            std::env::set_current_dir(&turn.cwd).map_err(|e| format!("{}: {e}", turn.cwd))?;
        }
        let mut messages: Vec<Message> = turn
            .history
            .into_iter()
            .map(serde_json::from_value)
            .collect::<Result<_, _>>()
            .map_err(|e| format!("The history of the session cannot be read: {e}"))?;
        messages.push(Message::user(&turn.text));

        let interrupt = InterruptController::new();
        let agent = crate::commands::chat_agent(
            &self.config,
            &self.tools,
            &self.model,
            &turn.session_id,
            interrupt.clone(),
        );
        agent.set_session(&turn.session_id);
        let run = agent.run(messages, None);
        tokio::pin!(run);
        let result = tokio::select! {
            result = &mut run => result,
            () = turn.cancel.cancelled() => {
                interrupt.interrupt(None);
                run.await
            }
        }
        .map_err(|e| e.to_string())?;

        let answer = result
            .messages
            .iter()
            .rev()
            .take_while(|m| m.role != MessageRole::User)
            .find_map(|m| {
                (m.role == MessageRole::Assistant)
                    .then(|| m.content.clone())
                    .flatten()
                    .filter(|text| !text.is_empty())
            })
            .unwrap_or_default();
        if answer.is_empty() && !turn.cancel.is_cancelled() {
            return Err("The model gave no answer".to_string());
        }
        let history = result
            .messages
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?;
        Ok(PromptReply { answer, history })
    }
}

/// Asks the editor before a dangerous command runs.
pub struct AcpApproval(pub AcpClient);

#[async_trait]
impl ApprovalBackend for AcpApproval {
    async fn confirm(&self, request: &ApprovalRequest) -> ApprovalChoice {
        let (command, description) = (&request.command, &request.description);
        let Some(session) = hermes_core::session_scope::current_session() else {
            return ApprovalChoice::Unavailable;
        };
        // A child of `delegate_task` asks in the session of its parent.
        let session = session.split("::").next().unwrap_or_default();
        let options: Vec<Value> = hermes_acp::permissions::default_permission_options()
            .into_iter()
            .map(|o| json!({"optionId": o.option_id, "name": o.name, "kind": o.kind.to_string()}))
            .collect();
        let reply = self
            .0
            .request(
                "session/request_permission",
                json!({
                    "sessionId": session,
                    "toolCall": {
                        "toolCallId": uuid::Uuid::new_v4().to_string(),
                        "title": format!("{description}: {command}"),
                        "kind": "execute",
                        "status": "pending",
                    },
                    "options": options,
                }),
            )
            .await;
        match reply {
            // The editor is gone.
            None => ApprovalChoice::Unavailable,
            Some(reply) => match reply["outcome"]["optionId"].as_str() {
                Some("allow_once") => ApprovalChoice::Once,
                Some("allow_always") => ApprovalChoice::Session,
                _ => ApprovalChoice::Deny,
            },
        }
    }
}
