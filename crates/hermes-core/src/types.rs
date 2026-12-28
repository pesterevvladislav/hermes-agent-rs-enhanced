use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// MessageRole
// ---------------------------------------------------------------------------

/// Role of a message participant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageRole {
    System,
    User,
    Assistant,
    Tool,
}

// ---------------------------------------------------------------------------
// CacheControl
// ---------------------------------------------------------------------------

/// Cache hint type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheType {
    Ephemeral,
    Persistent,
}

/// Cache control annotation for a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheControl {
    pub cache_type: CacheType,
}

// ---------------------------------------------------------------------------
// FunctionCall / ToolCall
// ---------------------------------------------------------------------------

/// A function call within a tool call.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FunctionCall {
    pub name: String,
    pub arguments: String,
}

/// A tool call emitted by the assistant.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolCall {
    #[serde(default)]
    pub id: String,
    #[serde(flatten)]
    pub function: FunctionCall,
}

// ---------------------------------------------------------------------------
// ReasoningContent
// ---------------------------------------------------------------------------

/// Format of the reasoning content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningFormat {
    Simple,
    Details,
}

/// Reasoning content parsed from the LLM response.
///
/// Supports multiple formats used by different providers:
/// - `reasoning_content` (simple string)
/// - `reasoning` (simple string)
/// - `reasoning_details` (structured array)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReasoningContent {
    pub text: String,
    pub format: ReasoningFormat,
}

impl ReasoningContent {
    /// Parse reasoning content from a raw JSON value.
    ///
    /// Accepts:
    /// - A plain string (from `reasoning_content` or `reasoning`)
    /// - An object with a `text` field
    /// - An array of objects with `text` fields (from `reasoning_details`)
    pub fn from_value(value: &serde_json::Value) -> Option<Self> {
        match value {
            serde_json::Value::String(s) => Some(ReasoningContent {
                text: s.clone(),
                format: ReasoningFormat::Simple,
            }),
            serde_json::Value::Object(map) => {
                map.get("text")
                    .and_then(|v| v.as_str())
                    .map(|text| ReasoningContent {
                        text: text.to_string(),
                        format: ReasoningFormat::Details,
                    })
            }
            serde_json::Value::Array(arr) => {
                let text = arr
                    .iter()
                    .filter_map(|item| item.get("text").and_then(|v| v.as_str()))
                    .collect::<Vec<_>>()
                    .join("\n");
                if text.is_empty() {
                    None
                } else {
                    Some(ReasoningContent {
                        text,
                        format: ReasoningFormat::Details,
                    })
                }
            }
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Message
// ---------------------------------------------------------------------------

/// A single message in a conversation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Message {
    pub role: MessageRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<CacheControl>,
    /// Messages API signature of `reasoning_content`; the thought goes back with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_signature: Option<String>,
    /// Why the model stopped (`stop`, `length`, `tool_calls`, `interrupted`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
    /// When a user message was sent. The model reads it in front of the text,
    /// so the system prompt stays the same between turns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_at: Option<String>,
    /// Pictures the user attached to this message. The providers send them next to the text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageAttachment>,
}

/// A picture attached to a user message: a stored copy and its checked media type.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImageAttachment {
    /// Path of the stored copy.
    pub path: String,
    /// `image/png`, `image/jpeg`, `image/gif` or `image/webp`.
    pub media_type: String,
}

impl Message {
    /// Create a system message.
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: MessageRole::System,
            content: Some(content.into()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            cache_control: None,
            reasoning_signature: None,
            finish_reason: None,
            sent_at: None,
            images: Vec::new(),
        }
    }

    /// Create a user message.
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: MessageRole::User,
            content: Some(content.into()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            cache_control: None,
            reasoning_signature: None,
            finish_reason: None,
            sent_at: None,
            images: Vec::new(),
        }
    }

    /// Create an assistant message with text content.
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: MessageRole::Assistant,
            content: Some(content.into()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            cache_control: None,
            reasoning_signature: None,
            finish_reason: None,
            sent_at: None,
            images: Vec::new(),
        }
    }

    /// Create an assistant message with tool calls.
    pub fn assistant_with_tool_calls(content: Option<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: MessageRole::Assistant,
            content,
            tool_calls: Some(tool_calls),
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            cache_control: None,
            reasoning_signature: None,
            finish_reason: None,
            sent_at: None,
            images: Vec::new(),
        }
    }

    /// Create a tool result message.
    pub fn tool_result(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: MessageRole::Tool,
            content: Some(content.into()),
            tool_calls: None,
            tool_call_id: Some(tool_call_id.into()),
            name: None,
            reasoning_content: None,
            cache_control: None,
            reasoning_signature: None,
            finish_reason: None,
            sent_at: None,
            images: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// ToolResult
// ---------------------------------------------------------------------------

/// Result from executing a tool call.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolResult {
    pub tool_call_id: String,
    pub content: String,
    #[serde(default)]
    pub is_error: bool,
}

impl ToolResult {
    /// Create a successful tool result.
    pub fn ok(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            tool_call_id: tool_call_id.into(),
            content: content.into(),
            is_error: false,
        }
    }

    /// Create an error tool result.
    pub fn err(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            tool_call_id: tool_call_id.into(),
            content: content.into(),
            is_error: true,
        }
    }
}

// ---------------------------------------------------------------------------
// UsageStats / ToolErrorRecord / AgentResult
// ---------------------------------------------------------------------------

/// Token usage statistics from an LLM response.
///
/// `prompt_tokens` is the whole prompt of a request: uncached input plus the
/// cached part. `cache_read_tokens` and `cache_write_tokens` say how much of
/// it the provider read from or wrote to its prompt cache (both are inside
/// `prompt_tokens`, never added to it again).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct UsageStats {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_cost: Option<f64>,
    /// Prompt tokens served from the provider's prompt cache.
    #[serde(default)]
    pub cache_read_tokens: u64,
    /// Prompt tokens written to the provider's prompt cache.
    #[serde(default)]
    pub cache_write_tokens: u64,
}

impl UsageStats {
    /// Share of the prompt that the provider read from its cache, in whole
    /// percent. `None` without cache reads: a provider that reports nothing
    /// about its cache must not show an alarming `0%`.
    pub fn cache_read_percent(&self) -> Option<u64> {
        if self.prompt_tokens == 0 || self.cache_read_tokens == 0 {
            return None;
        }
        let share = self.cache_read_tokens as f64 / self.prompt_tokens as f64 * 100.0;
        Some((share.round() as u64).min(100))
    }

    /// Add the counters of another request. The cost estimate adds up when
    /// both sides have one, else the side that has it stays.
    pub fn accumulate(&mut self, other: &UsageStats) {
        self.prompt_tokens += other.prompt_tokens;
        self.completion_tokens += other.completion_tokens;
        self.total_tokens += other.total_tokens;
        self.cache_read_tokens += other.cache_read_tokens;
        self.cache_write_tokens += other.cache_write_tokens;
        self.estimated_cost = match (self.estimated_cost, other.estimated_cost) {
            (Some(a), Some(b)) => Some(a + b),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
    }
}

/// Record of a tool error during execution.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolErrorRecord {
    pub tool_name: String,
    pub error: String,
    pub turn: u32,
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// Final result of an agent run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct AgentResult {
    pub messages: Vec<Message>,
    pub finished_naturally: bool,
    /// Why the turn ended without a usable answer. `messages` still holds the work done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub total_turns: u32,
    #[serde(default)]
    pub tool_errors: Vec<ToolErrorRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<UsageStats>,
    /// Set when the loop stopped due to [`crate::AgentError::Interrupted`] (Python parity).
    #[serde(default, skip_serializing_if = "is_false")]
    pub interrupted: bool,
    /// Estimated session spend in USD when cost tracking is active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_cost_usd: Option<f64>,
    /// Hook / plugin parity: `on_session_start` ran this run (new session, not restored prompt).
    #[serde(default, skip_serializing_if = "is_false")]
    pub session_started_hooks_fired: bool,
}

// ---------------------------------------------------------------------------
// BudgetConfig
// ---------------------------------------------------------------------------

/// Budget configuration for constraining output sizes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BudgetConfig {
    pub max_result_size_chars: usize,
    pub max_aggregate_chars: usize,
}

impl Default for BudgetConfig {
    fn default() -> Self {
        Self {
            max_result_size_chars: 100_000,
            max_aggregate_chars: 1_000_000,
        }
    }
}

// ---------------------------------------------------------------------------
// LlmResponse
// ---------------------------------------------------------------------------

/// Complete response from an LLM provider.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LlmResponse {
    pub message: Message,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<UsageStats>,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
}

// ---------------------------------------------------------------------------
// Streaming types
// ---------------------------------------------------------------------------

/// Delta for a function call within a streaming tool call.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FunctionCallDelta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<String>,
}

/// Delta for a tool call within a streaming response.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolCallDelta {
    pub index: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function: Option<FunctionCallDelta>,
}

/// Delta content in a streaming chunk.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StreamDelta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCallDelta>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra: Option<serde_json::Value>,
}

/// A single chunk from a streaming LLM response.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StreamChunk {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<StreamDelta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<UsageStats>,
}

// ---------------------------------------------------------------------------
// Skill and Memory types (referenced by trait definitions)
// ---------------------------------------------------------------------------

/// Metadata for a skill listing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SkillMeta {
    pub name: String,
    pub category: Option<String>,
    pub description: Option<String>,
}

/// A skill definition.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Skill {
    pub name: String,
    pub content: String,
    pub category: Option<String>,
    pub description: Option<String>,
}

// ---------------------------------------------------------------------------
// CommandOutput (referenced by TerminalBackend trait)
// ---------------------------------------------------------------------------

/// Output from a terminal command execution.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CommandOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_message_construction() {
        let msg = Message::user("Hello");
        assert_eq!(msg.role, MessageRole::User);
        assert_eq!(msg.content.as_deref(), Some("Hello"));

        let msg = Message::system("You are helpful");
        assert_eq!(msg.role, MessageRole::System);
    }

    #[test]
    fn test_tool_result() {
        let ok = ToolResult::ok("call_1", "result text");
        assert!(!ok.is_error);

        let err = ToolResult::err("call_2", "failed");
        assert!(err.is_error);
    }

    #[test]
    fn test_reasoning_content_from_string() {
        let val = serde_json::Value::String("thinking...".to_string());
        let rc = ReasoningContent::from_value(&val).unwrap();
        assert_eq!(rc.text, "thinking...");
        assert_eq!(rc.format, ReasoningFormat::Simple);
    }

    #[test]
    fn test_reasoning_content_from_array() {
        let val = serde_json::json!([
            {"text": "step 1"},
            {"text": "step 2"}
        ]);
        let rc = ReasoningContent::from_value(&val).unwrap();
        assert_eq!(rc.text, "step 1\nstep 2");
        assert_eq!(rc.format, ReasoningFormat::Details);
    }

    #[test]
    fn test_serde_message_role() {
        let json = serde_json::to_string(&MessageRole::Assistant).unwrap();
        assert_eq!(json, "\"assistant\"");
        let role: MessageRole = serde_json::from_str(&json).unwrap();
        assert_eq!(role, MessageRole::Assistant);
    }

    #[test]
    fn test_budget_config_default() {
        let bc = BudgetConfig::default();
        assert_eq!(bc.max_result_size_chars, 100_000);
        assert_eq!(bc.max_aggregate_chars, 1_000_000);
    }

    #[test]
    fn cache_read_percent_is_the_cached_share_of_the_prompt() {
        let usage = UsageStats {
            prompt_tokens: 52_100,
            cache_read_tokens: 50_000,
            ..Default::default()
        };
        assert_eq!(usage.cache_read_percent(), Some(96));
    }

    #[test]
    fn cache_read_percent_is_none_without_cache_reads() {
        assert_eq!(UsageStats::default().cache_read_percent(), None);
        let cold = UsageStats {
            prompt_tokens: 1000,
            cache_write_tokens: 1000,
            ..Default::default()
        };
        assert_eq!(cold.cache_read_percent(), None);
    }

    #[test]
    fn accumulate_adds_counters_and_cost() {
        let mut sum = UsageStats {
            prompt_tokens: 40_000,
            completion_tokens: 10,
            total_tokens: 40_010,
            estimated_cost: Some(0.5),
            cache_read_tokens: 30_000,
            cache_write_tokens: 100,
        };
        sum.accumulate(&UsageStats {
            prompt_tokens: 45_000,
            completion_tokens: 20,
            total_tokens: 45_020,
            estimated_cost: None,
            cache_read_tokens: 44_000,
            cache_write_tokens: 0,
        });
        assert_eq!(sum.prompt_tokens, 85_000);
        assert_eq!(sum.completion_tokens, 30);
        assert_eq!(sum.total_tokens, 85_030);
        assert_eq!(sum.cache_read_tokens, 74_000);
        assert_eq!(sum.cache_write_tokens, 100);
        assert_eq!(sum.estimated_cost, Some(0.5));
    }
}
