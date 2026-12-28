//! Automatic context-window compression for long conversations.
//!
//! Port of Python `agent.context_compressor.ContextCompressor` (738 LoC).
//! See the Python source for a detailed algorithm description; the Rust
//! version mirrors it phase-for-phase:
//!
//! 1. **Prune** old `tool` results (cheap pre-pass, no LLM call)
//! 2. **Protect** head messages (system prompt + first exchange)
//! 3. **Find tail boundary** by token budget (~20K tokens of recent context)
//! 4. **Summarise** middle turns via the [`AuxiliaryClient`] using a
//!    structured Goal / Progress / Decisions / Files / Next-Steps prompt
//! 5. **Sanitise** orphaned tool_call / tool_result pairs so the API never
//!    receives mismatched IDs
//!
//! Iterative summary updates preserve information across multiple
//! compactions: the previous summary is fed back into the prompt and the
//! model is told to update rather than rewrite.

use std::sync::Arc;
use std::time::{Duration, Instant};

use hermes_core::{AgentError, LlmProvider, Message, MessageRole};
use hermes_intelligence::auxiliary::{
    AuxiliaryClient, AuxiliaryError, AuxiliaryRequest, AuxiliaryTask,
};

// ---------------------------------------------------------------------------
// Constants — kept aligned with Python module-level globals.
// ---------------------------------------------------------------------------

/// Banner prepended to every compaction summary so a downstream agent knows
/// some history has been compacted into prose.
pub const SUMMARY_PREFIX: &str =
    "[CONTEXT COMPACTION] Earlier turns in this conversation were compacted \
     to save context space. The summary below describes work that was \
     already completed, and the current session state may still reflect \
     that work (for example, files may already be changed). Use the summary \
     and the current state to continue from where things left off, and \
     avoid repeating work:";

/// Older banner from v1 — stripped before re-applying [`SUMMARY_PREFIX`] so
/// iterative updates don't accumulate prefixes.
pub const LEGACY_SUMMARY_PREFIX: &str = "[CONTEXT SUMMARY]:";

/// Placeholder substituted for old, oversized tool results.
pub const PRUNED_TOOL_PLACEHOLDER: &str = "[Old tool output cleared to save context space]";

const MIN_SUMMARY_TOKENS: u64 = 2_000;
const SUMMARY_RATIO: f64 = 0.20;
const SUMMARY_TOKENS_CEILING: u64 = 12_000;
const CHARS_PER_TOKEN: usize = 4;
const SMALL_WINDOW_LIMIT: u64 = 512_000;
const SMALL_WINDOW_THRESHOLD: f64 = 0.75;
/// Tokens of the summary window that the instructions of the request take.
/// Assumption: the template is about 600 tokens; `build_summary_prompt` of an
/// empty block measures it.
const SUMMARY_PROMPT_TOKENS: u64 = 1_000;
const SUMMARY_FAILURE_COOLDOWN: Duration = Duration::from_secs(600);
/// Compactions in a row whose next real prompt still met the threshold: the
/// automatic pass stops (reference `_tripped`).
const INEFFECTIVE_STRIKES_TO_BLOCK: u32 = 2;
/// How long the automatic pass stays stopped before one probe (reference
/// `_ANTI_THRASH_RECOVERY_SECONDS`).
const ANTI_THRASH_RECOVERY: Duration = Duration::from_secs(300);
/// Line before the verbatim copy of the current user request in a summary.
const LATEST_REQUEST_HEADER: &str = "Latest user request (verbatim):";

// Truncation limits for the summariser input (per Python class constants).
const CONTENT_MAX: usize = 6_000;
const CONTENT_HEAD: usize = 4_000;
const CONTENT_TAIL: usize = 1_500;
const TOOL_ARGS_MAX: usize = 1_500;
const TOOL_ARGS_HEAD: usize = 1_200;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Errors returned by [`ContextCompressor`] operations.
#[derive(Debug, thiserror::Error)]
pub enum CompressionError {
    /// The auxiliary call could not produce a summary and the cooldown is
    /// active. The caller should fall through to the static fallback marker.
    #[error("summarisation cooldown active for another {0:?}")]
    CooldownActive(Duration),

    /// The underlying auxiliary client failed in a non-retryable way.
    #[error("auxiliary client error: {0}")]
    Auxiliary(#[from] AuxiliaryError),

    /// The LLM provider returned an error during the summarisation call.
    #[error("LLM provider error: {0}")]
    Llm(#[from] AgentError),

    /// The auxiliary model answered with an empty summary.
    #[error("the auxiliary model returned an empty summary")]
    EmptySummary,
}

// ---------------------------------------------------------------------------
// Backwards-compatible helper kept from the old stub.
// ---------------------------------------------------------------------------

/// Build a compact summary text from older messages via an LLM provider.
///
/// Lightweight one-shot helper retained for callers that don't want the full
/// [`ContextCompressor`] state machine.
pub async fn summarize_messages_with_llm(
    provider: &dyn LlmProvider,
    messages: &[Message],
    model: Option<&str>,
) -> Result<String, AgentError> {
    let mut prompt_messages = Vec::with_capacity(2 + messages.len());
    prompt_messages.push(Message::system(
        "Summarize the conversation into concise bullets. Preserve facts, decisions, todos, file paths, and unresolved questions.",
    ));
    prompt_messages.push(Message::user(
        "Return only the summary text. Keep it under 3000 characters.",
    ));
    prompt_messages.extend_from_slice(messages);

    let resp = provider
        .chat_completion(&prompt_messages, &[], Some(700), Some(0.1), model, None)
        .await?;

    Ok(resp
        .message
        .content
        .unwrap_or_else(|| "[summary unavailable]".to_string()))
}

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Tunable options for [`ContextCompressor`]. All fields default to the
/// Python implementation's defaults.
#[derive(Debug, Clone)]
pub struct CompressorConfig {
    /// Total context window (in tokens) of the *primary* model the
    /// compressor protects.
    pub context_length: u64,
    /// Compression triggers when prompt tokens exceed this fraction of
    /// `context_length`.
    pub threshold_percent: f64,
    /// Absolute cap on the trigger, in tokens: compression fires at the lower
    /// of the ratio-based threshold and this count. `0` means no cap.
    pub threshold_tokens_cap: u64,
    /// Number of head messages always preserved verbatim (system prompt +
    /// first turns).
    pub protect_first_n: usize,
    /// Hard minimum number of tail messages to protect; the token-budget
    /// cut may keep more.
    pub protect_last_n: usize,
    /// Fraction of `threshold_tokens` to spend on the summary itself.
    pub summary_target_ratio: f64,
    /// Optional override of the auxiliary model used for summarisation.
    pub summary_model_override: Option<String>,
    /// Context window of the model that writes the summary; `0` is unknown.
    pub summary_window: u64,
    /// Suppress `tracing::info!` chatter — useful for batch / test runs.
    pub quiet_mode: bool,
}

impl Default for CompressorConfig {
    fn default() -> Self {
        Self {
            context_length: 200_000,
            threshold_percent: 0.50,
            threshold_tokens_cap: 0,
            protect_first_n: 3,
            protect_last_n: 20,
            summary_target_ratio: 0.20,
            summary_model_override: None,
            summary_window: 0,
            quiet_mode: false,
        }
    }
}

// ---------------------------------------------------------------------------
// ContextCompressor
// ---------------------------------------------------------------------------

/// Answer of [`ContextCompressor::automatic_gate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutomaticGate {
    /// The automatic pass may run.
    Open,
    /// Paused after repeated ineffective passes; `announce` is true on the
    /// first check of a pause, the one that should tell the user.
    Blocked { announce: bool },
}

/// Startup log line. The percentage is the real share of the window the
/// threshold has, so a cap on the threshold shows up in it.
fn init_log_line(
    context_length: u64,
    threshold_tokens: u64,
    summary_ratio: f64,
    tail_budget: u64,
) -> String {
    format!(
        "Context compressor initialised: context_length={} threshold={} ({:.0}%) target_ratio={:.0}% tail_budget={}",
        context_length,
        threshold_tokens,
        threshold_tokens as f64 * 100.0 / context_length.max(1) as f64,
        summary_ratio * 100.0,
        tail_budget,
    )
}

/// Compresses conversation context when approaching the model's context
/// limit. Mirrors `agent.context_compressor.ContextCompressor`.
pub struct ContextCompressor {
    config: CompressorConfig,
    auxiliary: Arc<AuxiliaryClient>,

    // Derived budgets, fixed at construction time.
    threshold_tokens: u64,
    tail_token_budget: u64,
    max_summary_tokens: u64,

    // Dynamic state.
    compression_count: u64,
    last_prompt_tokens: u64,
    /// `estimate_messages_tokens` of the history that `last_prompt_tokens`
    /// measured; the difference to the history now is what the last
    /// response did not see (tool results added since).
    last_history_estimate: u64,
    /// Compactions whose next real prompt still met the threshold, in a row.
    ineffective_count: u32,
    /// A compaction ran and no real prompt size came back yet.
    verdict_armed: bool,
    /// End of the pause of the automatic pass; armed on the first blocked check.
    anti_thrash_until: Option<Instant>,
    /// The feed note about the pause was already given.
    block_announced: bool,
    previous_summary: Option<String>,
    failure_cooldown_until: Option<Instant>,
    /// One-shot extra text for the next summary prompt (memory provider
    /// notes). Kept out of the history so the system block never changes.
    pre_compress_note: Option<String>,
}

impl ContextCompressor {
    /// Create a compressor for `model` with the given configuration.
    ///
    /// Token budgets are derived eagerly so they don't change as the
    /// compressor is used. To re-target a different model, build a new
    /// instance.
    pub fn new(config: CompressorConfig, auxiliary: Arc<AuxiliaryClient>) -> Self {
        let summary_ratio = config.summary_target_ratio.clamp(0.10, 0.80);
        // A small window compresses later (reference `_effective_threshold_percent`).
        let share = if config.context_length < SMALL_WINDOW_LIMIT {
            config.threshold_percent.max(SMALL_WINDOW_THRESHOLD)
        } else {
            config.threshold_percent
        };
        let ratio_threshold = (config.context_length as f64 * share) as u64;
        let mut threshold_tokens = match config.threshold_tokens_cap {
            0 => ratio_threshold,
            cap => ratio_threshold.min(cap),
        };
        // The history must reach the summary model before it is too long for it.
        if config.summary_window > 0 {
            threshold_tokens = threshold_tokens.min(config.summary_window);
        }
        let target_tokens = (threshold_tokens as f64 * summary_ratio) as u64;
        let mut max_summary_tokens =
            ((config.context_length as f64 * 0.05) as u64).min(SUMMARY_TOKENS_CEILING);
        // The answer takes room of the same window as the request.
        if config.summary_window > 0 {
            max_summary_tokens = max_summary_tokens.min(config.summary_window / 8);
        }

        if !config.quiet_mode {
            tracing::info!(
                "{}",
                init_log_line(
                    config.context_length,
                    threshold_tokens,
                    summary_ratio,
                    target_tokens
                )
            );
        }

        Self {
            config: CompressorConfig {
                summary_target_ratio: summary_ratio,
                ..config
            },
            auxiliary,
            threshold_tokens,
            tail_token_budget: target_tokens,
            max_summary_tokens,
            compression_count: 0,
            last_prompt_tokens: 0,
            last_history_estimate: 0,
            ineffective_count: 0,
            verdict_armed: false,
            anti_thrash_until: None,
            block_announced: false,
            previous_summary: None,
            failure_cooldown_until: None,
            pre_compress_note: None,
        }
    }

    /// Total in-window threshold (tokens). Compression triggers above this.
    pub fn threshold_tokens(&self) -> u64 {
        self.threshold_tokens
    }

    /// Prompt tokens of the last request, as set by [`update_from_usage`](Self::update_from_usage).
    pub fn last_prompt_tokens(&self) -> u64 {
        self.last_prompt_tokens
    }

    /// Extra text for the next summary prompt only (for example memory
    /// provider notes). Replaces a note that was set before and not used.
    pub fn set_pre_compress_note(&mut self, note: Option<String>) {
        self.pre_compress_note = note;
    }

    /// How many compactions this instance has performed.
    pub fn compression_count(&self) -> u64 {
        self.compression_count
    }

    /// Update the tracked usage from the latest response.
    pub fn update_from_usage(&mut self, prompt_tokens: u64) {
        self.last_prompt_tokens = prompt_tokens;
    }

    /// Compression trigger predicate.
    pub fn should_compress(&self, current_prompt_tokens: Option<u64>) -> bool {
        current_prompt_tokens.unwrap_or(self.last_prompt_tokens) >= self.threshold_tokens
    }

    /// Take the real prompt size of a response whose request held
    /// `history_estimate` tokens of history (`estimate_messages_tokens`).
    /// Besides [`update_from_usage`](Self::update_from_usage) this judges the
    /// last compaction, as the reference `_apply_real_prompt_verdict` does: a
    /// real size still at the threshold is one strike, a size below it clears
    /// the strikes. The system prompt and tool schemas cannot be compacted;
    /// when they alone meet the threshold, every pass would run again.
    pub fn record_real_prompt(&mut self, prompt_tokens: u64, history_estimate: u64) {
        if prompt_tokens > 0 {
            if prompt_tokens < self.threshold_tokens {
                self.ineffective_count = 0;
            } else if self.verdict_armed {
                self.ineffective_count = self.ineffective_count.saturating_add(1);
            }
        }
        // The flag is used up by the first real response after a pass.
        self.verdict_armed = false;
        self.update_from_usage(prompt_tokens);
        self.last_history_estimate = history_estimate;
    }

    /// Size of the next request: the last real prompt plus what the history
    /// gained since that response (tool results), never less than the last
    /// real prompt. Without a response yet, the estimate of the history.
    pub fn estimated_prompt_tokens(&self, history_estimate: u64) -> u64 {
        match self.last_prompt_tokens {
            0 => history_estimate,
            known => known + history_estimate.saturating_sub(self.last_history_estimate),
        }
    }

    /// After a pass: the known size minus the estimated drop of the history,
    /// so the constant part (system prompt, tool schemas) stays in it.
    pub fn note_compacted(&mut self, estimate_before: u64, estimate_after: u64) {
        let known = self.estimated_prompt_tokens(estimate_before);
        self.last_prompt_tokens =
            known.saturating_sub(estimate_before.saturating_sub(estimate_after));
        self.last_history_estimate = estimate_after;
    }

    /// Gate of the automatic pass (not of `/compress` or of the forced pass
    /// after a context overflow). Two strikes stop it for
    /// [`ANTI_THRASH_RECOVERY`]; then one probe runs (strikes go to 1), and
    /// when that is ineffective too the pause starts again. `now` is a
    /// parameter so a test needs no sleep.
    pub fn automatic_gate(&mut self, now: Instant) -> AutomaticGate {
        if self.ineffective_count < INEFFECTIVE_STRIKES_TO_BLOCK {
            self.anti_thrash_until = None;
            self.block_announced = false;
            return AutomaticGate::Open;
        }
        match self.anti_thrash_until {
            None => self.anti_thrash_until = Some(now + ANTI_THRASH_RECOVERY),
            Some(until) if now >= until => {
                self.anti_thrash_until = None;
                self.block_announced = false;
                self.ineffective_count = INEFFECTIVE_STRIKES_TO_BLOCK - 1;
                return AutomaticGate::Open;
            }
            Some(_) => {}
        }
        let announce = !self.block_announced;
        self.block_announced = true;
        AutomaticGate::Blocked { announce }
    }

    // ------------------------------------------------------------------
    // Phase 1: tool-output pruning (cheap, no LLM call).
    // ------------------------------------------------------------------

    /// Replace the contents of old, oversized `tool` messages with a short
    /// placeholder. The most recent messages (within `protect_tail_tokens`,
    /// or the last `protect_tail_count` if no token budget supplied) are
    /// left untouched.
    ///
    /// Returns `(messages, pruned_count)`.
    pub fn prune_old_tool_results(
        &self,
        messages: &[Message],
        protect_tail_count: usize,
        protect_tail_tokens: Option<u64>,
    ) -> (Vec<Message>, usize) {
        if messages.is_empty() {
            return (Vec::new(), 0);
        }

        let n = messages.len();
        let mut result: Vec<Message> = messages.to_vec();
        let mut pruned = 0;

        let prune_boundary = if let Some(budget) = protect_tail_tokens.filter(|b| *b > 0) {
            // Token-budget walk backward.
            let mut accumulated: u64 = 0;
            let mut boundary = n;
            let min_protect = protect_tail_count.min(n.saturating_sub(1));
            for i in (0..n).rev() {
                let msg = &result[i];
                let mut msg_tokens = chars_to_tokens(content_len(msg)) + 10;
                if let Some(tcs) = msg.tool_calls.as_ref() {
                    for tc in tcs {
                        msg_tokens += chars_to_tokens(tc.function.arguments.len());
                    }
                }
                if accumulated + msg_tokens > budget && (n - i) >= min_protect {
                    boundary = i;
                    break;
                }
                accumulated += msg_tokens;
                boundary = i;
            }
            boundary.max(n.saturating_sub(min_protect))
        } else {
            n.saturating_sub(protect_tail_count)
        };

        for msg in result.iter_mut().take(prune_boundary) {
            if msg.role != MessageRole::Tool {
                continue;
            }
            let content = msg.content.as_deref().unwrap_or("");
            if content.is_empty() || content == PRUNED_TOOL_PLACEHOLDER {
                continue;
            }
            if content.len() > 200 {
                msg.content = Some(PRUNED_TOOL_PLACEHOLDER.to_string());
                pruned += 1;
            }
        }

        (result, pruned)
    }

    // ------------------------------------------------------------------
    // Phase 4: summary budget + serialisation.
    // ------------------------------------------------------------------

    fn compute_summary_budget(&self, turns: &[Message]) -> u64 {
        let content_tokens = estimate_messages_tokens(turns);
        let budget = (content_tokens as f64 * SUMMARY_RATIO) as u64;
        budget.clamp(
            MIN_SUMMARY_TOKENS,
            self.max_summary_tokens.max(MIN_SUMMARY_TOKENS),
        )
    }

    fn serialize_for_summary(&self, turns: &[Message]) -> String {
        let mut parts = Vec::with_capacity(turns.len());
        for msg in turns {
            let role = msg.role;
            let mut raw_content = msg.content.clone().unwrap_or_default();
            // The block of the latest request ends an earlier summary. The summary
            // model must not see it: it could copy the block into its answer.
            if is_summary_message(msg) {
                if let Some((body, _)) = raw_content.split_once(LATEST_REQUEST_HEADER) {
                    raw_content = body.trim_end().to_owned();
                }
            }

            let content = truncate_middle(&raw_content, CONTENT_MAX, CONTENT_HEAD, CONTENT_TAIL);
            match role {
                MessageRole::Tool => {
                    let id = msg.tool_call_id.as_deref().unwrap_or("");
                    parts.push(format!("[TOOL RESULT {}]: {}", id, content));
                }
                MessageRole::Assistant => {
                    let mut body = content;
                    if let Some(tcs) = msg.tool_calls.as_ref() {
                        if !tcs.is_empty() {
                            let mut tc_parts = Vec::with_capacity(tcs.len());
                            for tc in tcs {
                                let args = if tc.function.arguments.len() > TOOL_ARGS_MAX {
                                    format!(
                                        "{}...",
                                        take_chars(&tc.function.arguments, TOOL_ARGS_HEAD)
                                    )
                                } else {
                                    tc.function.arguments.clone()
                                };
                                tc_parts.push(format!("  {}({})", tc.function.name, args));
                            }
                            body.push_str("\n[Tool calls:\n");
                            body.push_str(&tc_parts.join("\n"));
                            body.push_str("\n]");
                        }
                    }
                    parts.push(format!("[ASSISTANT]: {}", body));
                }
                _ => {
                    parts.push(format!(
                        "[{}]: {}",
                        role_label(role).to_uppercase(),
                        content
                    ));
                }
            }
        }
        parts.join("\n\n")
    }

    fn build_summary_prompt(&self, content_block: &str, summary_budget: u64) -> String {
        if let Some(prev) = self.previous_summary.as_ref() {
            format!(
                "You are updating a context compaction summary. A previous compaction produced the summary below. \
New conversation turns have occurred since then and need to be incorporated.\n\n\
PREVIOUS SUMMARY:\n{prev}\n\nNEW TURNS TO INCORPORATE:\n{content_block}\n\n\
Update the summary using this exact structure. PRESERVE all existing information that is still relevant. \
ADD new progress. Move items from \"In Progress\" to \"Done\" when completed. Remove information only if it is clearly obsolete.\n\n\
{COMPACTION_TEMPLATE}\n\n\
Target ~{summary_budget} tokens. Be specific — include file paths, command outputs, error messages, and concrete values rather than vague descriptions.\n\n\
Write only the summary body. Do not include any preamble or prefix."
            )
        } else {
            format!(
                "Create a structured handoff summary for a later assistant that will continue this conversation after earlier turns are compacted.\n\n\
TURNS TO SUMMARIZE:\n{content_block}\n\nUse this exact structure:\n\n{COMPACTION_TEMPLATE}\n\n\
Target ~{summary_budget} tokens. Be specific — include file paths, command outputs, error messages, and concrete values rather than vague descriptions. \
The goal is to prevent the next assistant from repeating work or losing important details.\n\n\
Write only the summary body. Do not include any preamble or prefix."
            )
        }
    }

    /// `Err(CooldownActive)` while the pause after a failed summary runs.
    fn check_cooldown(&mut self) -> Result<(), CompressionError> {
        if let Some(deadline) = self.failure_cooldown_until {
            let now = Instant::now();
            if now < deadline {
                return Err(CompressionError::CooldownActive(deadline - now));
            }
            self.failure_cooldown_until = None;
        }
        Ok(())
    }

    /// Generate a structured summary of the supplied turns using the
    /// auxiliary client.
    ///
    /// Returns `Ok(Some(summary))` on success, `Ok(None)` when the cooldown
    /// is active, and `Err(...)` for hard auxiliary failures (which also
    /// arm the cooldown for `SUMMARY_FAILURE_COOLDOWN`).
    pub async fn generate_summary(
        &mut self,
        turns: &[Message],
    ) -> Result<Option<String>, CompressionError> {
        self.check_cooldown()?;

        let budget = self.compute_summary_budget(turns);
        let mut block = self.serialize_for_summary(turns);
        if self.config.summary_window > 0 {
            // Request = instructions + block + answer. A longer block (a resumed
            // chat, a smaller summary model) keeps its start and its end.
            let tokens = self
                .config
                .summary_window
                .saturating_sub(budget * 2 + SUMMARY_PROMPT_TOKENS)
                .max(SUMMARY_PROMPT_TOKENS);
            let room = tokens as usize * CHARS_PER_TOKEN;
            block = truncate_middle(&block, room, room / 3, room - room / 3);
        }
        let mut prompt = self.build_summary_prompt(&block, budget);
        if let Some(note) = self.pre_compress_note.take() {
            prompt.push_str(&format!(
                "\n\nADDITIONAL CONTEXT FROM MEMORY PROVIDERS (keep it in the summary):\n{note}"
            ));
        }

        let mut request =
            AuxiliaryRequest::new(AuxiliaryTask::Compression, vec![Message::user(prompt)])
                .with_max_tokens((budget * 2) as u32);
        if let Some(model) = self.config.summary_model_override.as_ref() {
            request = request.with_model(model.clone());
        }

        match self.auxiliary.call(request).await {
            Ok(resp) => {
                // The model can write the words of the request header itself. Cut
                // them (and only them): two headers in one summary make
                // `serialize_for_summary` and `request_to_carry` split at the
                // model's header and lose the text after it. An answer of only
                // those words is an empty summary.
                let body = resp
                    .text()
                    .map(|s| s.replace(LATEST_REQUEST_HEADER, "").trim().to_string())
                    .unwrap_or_default();
                if body.is_empty() {
                    self.arm_cooldown();
                    Ok(None)
                } else {
                    self.previous_summary = Some(body.clone());
                    Ok(Some(with_summary_prefix(&body)))
                }
            }
            Err(err) => {
                self.arm_cooldown();
                if !self.config.quiet_mode {
                    tracing::warn!(
                        "Failed to generate context summary: {err}. \
                         Further summary attempts paused for {:?}.",
                        SUMMARY_FAILURE_COOLDOWN
                    );
                }
                Err(CompressionError::Auxiliary(err))
            }
        }
    }

    fn arm_cooldown(&mut self) {
        self.failure_cooldown_until = Some(Instant::now() + SUMMARY_FAILURE_COOLDOWN);
    }

    // ------------------------------------------------------------------
    // Phase 5: tool-pair sanitiser.
    // ------------------------------------------------------------------

    /// Fix orphaned tool_call / tool_result pairs after compression.
    ///
    /// Thin wrapper over the free [`sanitize_tool_pairs`] that keeps the
    /// quiet-mode aware logging of the compressor.
    pub fn sanitize_tool_pairs(&self, messages: Vec<Message>) -> Vec<Message> {
        let (patched, dropped, stubs) = sanitize_tool_pairs_counted(messages);
        if !self.config.quiet_mode {
            if dropped > 0 {
                tracing::info!(
                    "Compression sanitiser: removed {} orphaned tool result(s)",
                    dropped
                );
            }
            if stubs > 0 {
                tracing::info!("Compression sanitiser: added {} stub tool result(s)", stubs);
            }
        }
        patched
    }

    // ------------------------------------------------------------------
    // Boundary alignment helpers.
    // ------------------------------------------------------------------

    fn align_boundary_forward(&self, messages: &[Message], idx: usize) -> usize {
        let mut idx = idx;
        while idx < messages.len() && messages[idx].role == MessageRole::Tool {
            idx += 1;
        }
        idx
    }

    fn align_boundary_backward(&self, messages: &[Message], idx: usize) -> usize {
        if idx == 0 || idx >= messages.len() {
            return idx;
        }
        let mut check = idx as isize - 1;
        while check >= 0 && messages[check as usize].role == MessageRole::Tool {
            check -= 1;
        }
        if check >= 0 {
            let candidate = &messages[check as usize];
            if candidate.role == MessageRole::Assistant
                && candidate
                    .tool_calls
                    .as_ref()
                    .map(|t| !t.is_empty())
                    .unwrap_or(false)
            {
                return check as usize;
            }
        }
        idx
    }

    fn find_tail_cut_by_tokens(
        &self,
        messages: &[Message],
        head_end: usize,
        token_budget: Option<u64>,
    ) -> usize {
        let budget = token_budget.unwrap_or(self.tail_token_budget);
        let n = messages.len();
        let min_tail = if n > head_end + 1 {
            3.min(n - head_end - 1)
        } else {
            0
        };
        let soft_ceiling = (budget as f64 * 1.5) as u64;
        let mut accumulated: u64 = 0;
        let mut cut_idx = n;

        for i in (head_end..n).rev() {
            let msg = &messages[i];
            let mut msg_tokens = chars_to_tokens(content_len(msg)) + 10;
            if let Some(tcs) = msg.tool_calls.as_ref() {
                for tc in tcs {
                    msg_tokens += chars_to_tokens(tc.function.arguments.len());
                }
            }
            if accumulated + msg_tokens > soft_ceiling && (n - i) >= min_tail {
                break;
            }
            accumulated += msg_tokens;
            cut_idx = i;
        }

        let fallback_cut = n.saturating_sub(min_tail);
        if cut_idx > fallback_cut {
            cut_idx = fallback_cut;
        }
        if cut_idx <= head_end {
            cut_idx = fallback_cut.max(head_end + 1);
        }
        let cut_idx = self.align_boundary_backward(messages, cut_idx);
        cut_idx.max(head_end + 1)
    }

    // ------------------------------------------------------------------
    // Main entry point.
    // ------------------------------------------------------------------

    /// Run a full compression pass on `messages`.
    ///
    /// `current_tokens` is used purely for logging — pass `None` to fall
    /// back to the last tracked `prompt_tokens` value.
    ///
    /// When the summary cannot be produced the dropped turns are replaced by
    /// a static marker. Use [`compress_checked`](Self::compress_checked) when
    /// the caller must keep its history unchanged on failure.
    pub async fn compress(
        &mut self,
        messages: Vec<Message>,
        current_tokens: Option<u64>,
    ) -> Vec<Message> {
        let original = messages.clone();
        // The lenient pass never reports an error; keep the input as a
        // defensive fallback instead of panicking.
        self.compress_impl(messages, current_tokens, false)
            .await
            .unwrap_or(original)
    }

    /// Like [`compress`](Self::compress), but a summary failure (auxiliary
    /// error, cooldown, empty summary) is returned as `Err` before anything
    /// is dropped, so the caller keeps its history as it was.
    pub async fn compress_checked(
        &mut self,
        messages: Vec<Message>,
        current_tokens: Option<u64>,
    ) -> Result<Vec<Message>, CompressionError> {
        self.compress_impl(messages, current_tokens, true).await
    }

    async fn compress_impl(
        &mut self,
        messages: Vec<Message>,
        current_tokens: Option<u64>,
        strict: bool,
    ) -> Result<Vec<Message>, CompressionError> {
        let n_messages = messages.len();
        let min_for_compress = self.config.protect_first_n + 3 + 1;
        if n_messages <= min_for_compress {
            if !self.config.quiet_mode {
                tracing::warn!(
                    "Cannot compress: only {} messages (need > {})",
                    n_messages,
                    min_for_compress,
                );
            }
            return Ok(messages);
        }
        if strict {
            // Before the log lines below: they must not report a compression
            // that the cooldown stops.
            self.check_cooldown()?;
        }

        let display_tokens = current_tokens
            .or(Some(self.last_prompt_tokens))
            .filter(|t| *t > 0)
            .unwrap_or_else(|| estimate_messages_tokens(&messages));

        // Phase 1: prune old tool results.
        let (messages, pruned_count) = self.prune_old_tool_results(
            &messages,
            self.config.protect_last_n,
            Some(self.tail_token_budget),
        );
        if pruned_count > 0 && !self.config.quiet_mode {
            tracing::info!(
                "Pre-compression: pruned {} old tool result(s)",
                pruned_count
            );
        }

        // Phase 2: determine boundaries.
        let compress_start = self.align_boundary_forward(&messages, self.config.protect_first_n);
        let compress_end = self.find_tail_cut_by_tokens(&messages, compress_start, None);
        if compress_start >= compress_end {
            return Ok(messages);
        }
        let turns_to_summarize: Vec<Message> = messages[compress_start..compress_end].to_vec();

        if !self.config.quiet_mode {
            let tail_msgs = n_messages - compress_end;
            tracing::info!(
                "Context compression triggered (history ~{} tokens, threshold {} for the whole request)",
                display_tokens,
                self.threshold_tokens
            );
            tracing::info!(
                "Summarising turns {}-{} ({} turns), protecting {} head + {} tail messages",
                compress_start + 1,
                compress_end,
                turns_to_summarize.len(),
                compress_start,
                tail_msgs
            );
        }

        // Phase 3: generate structured summary. A strict pass fails here,
        // before anything is dropped; a lenient pass uses a static marker.
        let summary: String = match self.generate_summary(&turns_to_summarize).await {
            Ok(Some(s)) => s,
            Ok(None) if strict => return Err(CompressionError::EmptySummary),
            Err(err) if strict => return Err(err),
            outcome => {
                if let Err(err) = outcome {
                    if !self.config.quiet_mode {
                        tracing::warn!("Summary generation error (using fallback): {err}");
                    }
                }
                if !self.config.quiet_mode {
                    tracing::warn!(
                        "Summary generation failed — inserting static fallback context marker"
                    );
                }
                let n_dropped = compress_end - compress_start;
                format!(
                    "{SUMMARY_PREFIX}\nSummary generation was unavailable. {n_dropped} \
                     conversation turns were removed to free context space but could not be \
                     summarized. The removed turns contained earlier work in this session. \
                     Continue based on the recent messages below and the current state of \
                     any files or resources."
                )
            }
        };

        // The current request can sit in the summarized part of a long tool
        // loop; the model must then continue from its words, not a paraphrase.
        let summary = match request_to_carry(&messages, compress_start..compress_end) {
            Some(text) => {
                let limit = (self.tail_token_budget as usize).saturating_mul(CHARS_PER_TOKEN);
                // The summary model never saw the block of an earlier summary
                // (`serialize_for_summary` drops it), so the summary stays whole.
                format!(
                    "{}\n\n{LATEST_REQUEST_HEADER}\n{}",
                    summary.trim_end(),
                    take_chars(&text, limit)
                )
            }
            None => summary,
        };

        // Phase 4: assemble the compressed message list. The head is kept
        // byte for byte (the system text feeds the provider prompt cache),
        // and the summary is always a user message: a system-role summary
        // would change the system block and an assistant-role one is not
        // something the user said.
        let mut compressed: Vec<Message> = Vec::with_capacity(messages.len());
        compressed.extend(messages[..compress_start].iter().cloned());
        compressed.push(Message {
            role: MessageRole::User,
            content: Some(summary),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            cache_control: None,
            reasoning_signature: None,
            sent_at: None,
            images: Vec::new(),
            finish_reason: None,
        });
        compressed.extend(messages[compress_end..].iter().cloned());

        self.compression_count += 1;
        // The next real prompt size tells whether this pass was enough.
        self.verdict_armed = true;
        let compressed = self.sanitize_tool_pairs(compressed);

        if !self.config.quiet_mode {
            let new_estimate = estimate_messages_tokens(&compressed);
            let saved_estimate = display_tokens.saturating_sub(new_estimate);
            tracing::info!(
                "Compressed: {} -> {} messages (~{} tokens saved)",
                n_messages,
                compressed.len(),
                saved_estimate
            );
            tracing::info!("Compression #{} complete", self.compression_count);
        }

        // Quiet the unused `messages` lint when min_tail forces a no-op above.
        drop(messages);
        Ok(compressed)
    }
}

// ---------------------------------------------------------------------------
// Free helpers.
// ---------------------------------------------------------------------------

const COMPACTION_TEMPLATE: &str = "## Goal\n[What the user is trying to accomplish]\n\n\
## Constraints & Preferences\n[User preferences, coding style, constraints, important decisions]\n\n\
## Progress\n### Done\n[Completed work — include specific file paths, commands run, results obtained]\n### In Progress\n[Work currently underway]\n### Blocked\n[Any blockers or issues encountered]\n\n\
## Key Decisions\n[Important technical decisions and why they were made]\n\n\
## Relevant Files\n[Files read, modified, or created — with brief note on each]\n\n\
## Next Steps\n[What needs to happen next to continue the work]\n\n\
## Critical Context\n[Any specific values, error messages, configuration details, or data that would be lost without explicit preservation]\n\n\
## Tools & Patterns\n[Which tools were used, how they were used effectively, and any tool-specific discoveries]";

const STUB_TOOL_RESULT: &str = "[Result from earlier conversation — see context summary above]";

/// Repair tool_call / tool_result structure of a request history.
///
/// Guarantees for the returned list (what Anthropic requires, and OpenAI
/// style APIs accept too):
/// - every tool result follows the assistant message that issued its call;
///   a result with an unknown id, no id, or one that comes before its call
///   is dropped;
/// - the results of an assistant message sit directly after it, in call
///   order (a displaced result is moved next to its call);
/// - a call without a result gets a stub result right after the assistant.
///
/// Returns the list plus the number of dropped results and added stubs.
fn sanitize_tool_pairs_counted(messages: Vec<Message>) -> (Vec<Message>, usize, usize) {
    use std::collections::HashMap;

    let n = messages.len();
    // Positions of tool results per call id, ascending.
    let mut results_by_id: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, m) in messages.iter().enumerate() {
        if m.role == MessageRole::Tool {
            if let Some(id) = m.tool_call_id.as_deref() {
                results_by_id.entry(id).or_default().push(i);
            }
        }
    }

    let mut claimed = vec![false; n];
    let mut out: Vec<Message> = Vec::with_capacity(n);
    let mut stubs = 0usize;
    for (i, m) in messages.iter().enumerate() {
        match m.role {
            // Emitted right after the assistant that owns it, or dropped.
            MessageRole::Tool => {}
            MessageRole::Assistant if m.tool_calls.as_ref().is_some_and(|t| !t.is_empty()) => {
                out.push(m.clone());
                for tc in m.tool_calls.iter().flatten() {
                    if tc.id.is_empty() {
                        continue;
                    }
                    let found = results_by_id
                        .get(tc.id.as_str())
                        .and_then(|pos| pos.iter().copied().find(|&j| j > i && !claimed[j]));
                    match found {
                        Some(j) => {
                            claimed[j] = true;
                            out.push(messages[j].clone());
                        }
                        None => {
                            stubs += 1;
                            out.push(Message {
                                role: MessageRole::Tool,
                                content: Some(STUB_TOOL_RESULT.into()),
                                tool_calls: None,
                                tool_call_id: Some(tc.id.clone()),
                                name: None,
                                reasoning_content: None,
                                cache_control: None,
                                reasoning_signature: None,
                                sent_at: None,
                                images: Vec::new(),
                                finish_reason: None,
                            });
                        }
                    }
                }
            }
            _ => out.push(m.clone()),
        }
    }

    let dropped = messages
        .iter()
        .enumerate()
        .filter(|(i, m)| m.role == MessageRole::Tool && !claimed[*i])
        .count();
    (out, dropped, stubs)
}

/// Repair tool_call / tool_result pairs so that no request carries a result
/// without its call (HTTP 400 on Anthropic). See [`sanitize_tool_pairs_counted`]
/// for the guarantees. Run it on every history before it goes to a provider.
pub fn sanitize_tool_pairs(messages: Vec<Message>) -> Vec<Message> {
    sanitize_tool_pairs_counted(messages).0
}

/// Result of one compression pass started by the agent loop or by `/compress`.
#[derive(Debug, Clone)]
pub struct CompressionOutcome {
    /// History after the pass; equal to the input when `compacted` is false.
    pub messages: Vec<Message>,
    /// Estimated tokens of the history before the pass.
    pub tokens_before: u64,
    /// Estimated tokens of the history after the pass.
    pub tokens_after: u64,
    /// Whether a summary replaced part of the history.
    pub compacted: bool,
}

impl CompressionOutcome {
    /// Feed note shown to the user after a successful pass.
    pub fn note(&self) -> String {
        compression_note(self.tokens_before, self.tokens_after)
    }
}

/// Feed note «сжато: было X, стало Y токенов» (X and Y are estimates).
pub fn compression_note(tokens_before: u64, tokens_after: u64) -> String {
    format!("сжато: было {tokens_before}, стало {tokens_after} токенов")
}

/// Feed note for a failed pass: the history was not changed.
pub fn compression_failure_note(err: &CompressionError) -> String {
    format!("сжатие не выполнено: {err}; история не изменена")
}

/// Feed note when the automatic pass is paused: the passes did not bring the
/// request under the threshold, so the part that cannot be compacted is big.
pub fn compression_paused_note() -> String {
    format!(
        "автосжатие приостановлено на {} с: после двух сжатий запрос всё ещё не меньше порога \
         (системный промпт и схемы инструментов не сжимаются); /compress работает",
        ANTI_THRASH_RECOVERY.as_secs()
    )
}

fn is_summary_message(m: &Message) -> bool {
    m.role == MessageRole::User
        && m.content.as_deref().is_some_and(|c| {
            let c = c.trim_start();
            c.starts_with(SUMMARY_PREFIX) || c.starts_with(LEGACY_SUMMARY_PREFIX)
        })
}

/// Index of the last user message that a person wrote: a summary message
/// (also the fallback marker) is a user message too, but not a request.
fn last_user_request_index(messages: &[Message]) -> Option<usize> {
    messages
        .iter()
        .rposition(|m| m.role == MessageRole::User && !is_summary_message(m))
}

/// The user request that a pass inside `summarized` would drop from view. A
/// person's message after the last summary wins. Without one, the request
/// lives in the block that an earlier pass appended to that summary; the new
/// summary takes it over, or the second pass of one tool loop would lose it.
fn request_to_carry(messages: &[Message], summarized: std::ops::Range<usize>) -> Option<String> {
    let real = last_user_request_index(messages);
    let last_summary = messages.iter().rposition(is_summary_message);
    if let Some(idx) = last_summary.filter(|s| real.is_none_or(|r| r < *s)) {
        let carried = summarized
            .contains(&idx)
            .then(|| messages[idx].content.as_deref())
            .flatten()
            .and_then(|c| c.split_once(LATEST_REQUEST_HEADER))
            .map(|(_, rest)| rest.strip_prefix('\n').unwrap_or(rest).to_owned());
        if carried.is_some() {
            return carried;
        }
    }
    real.filter(|r| summarized.contains(r))
        .and_then(|r| messages[r].content.clone())
}

/// Normalise summary text to the current compaction handoff format,
/// stripping any legacy / current prefix already present.
pub fn with_summary_prefix(summary: &str) -> String {
    let trimmed = summary.trim();
    let stripped = if let Some(rest) = trimmed.strip_prefix(LEGACY_SUMMARY_PREFIX) {
        rest.trim_start()
    } else if let Some(rest) = trimmed.strip_prefix(SUMMARY_PREFIX) {
        rest.trim_start()
    } else {
        trimmed
    };
    if stripped.is_empty() {
        SUMMARY_PREFIX.to_string()
    } else {
        format!("{SUMMARY_PREFIX}\n{stripped}")
    }
}

fn role_label(role: MessageRole) -> &'static str {
    match role {
        MessageRole::System => "system",
        MessageRole::User => "user",
        MessageRole::Assistant => "assistant",
        MessageRole::Tool => "tool",
    }
}

fn content_len(msg: &Message) -> usize {
    msg.content.as_deref().map(str::len).unwrap_or(0)
}

fn chars_to_tokens(chars: usize) -> u64 {
    (chars / CHARS_PER_TOKEN) as u64
}

fn truncate_middle(text: &str, max: usize, head: usize, tail: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let head_str = take_chars(text, head);
    let tail_str = take_chars_back(text, tail);
    format!("{head_str}\n...[truncated]...\n{tail_str}")
}

fn take_chars(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    let mut end = n;
    while !s.is_char_boundary(end) && end < s.len() {
        end += 1;
    }
    s[..end.min(s.len())].to_string()
}

fn take_chars_back(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    let mut start = s.len() - n;
    while !s.is_char_boundary(start) && start > 0 {
        start -= 1;
    }
    s[start..].to_string()
}

pub fn estimate_messages_tokens(messages: &[Message]) -> u64 {
    let mut total: usize = 0;
    for msg in messages {
        total += content_len(msg) + 10;
        // A picture counts by a fixed estimate, never by the length of its data.
        total += msg.images.len() * crate::images::TOKENS_PER_IMAGE * 4;
        if let Some(tcs) = msg.tool_calls.as_ref() {
            for tc in tcs {
                total += tc.function.name.len() + tc.function.arguments.len();
            }
        }
    }
    chars_to_tokens(total)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use hermes_core::{FunctionCall, ToolCall};
    use hermes_intelligence::auxiliary::{AuxiliarySource, ProviderCandidate};

    use async_trait::async_trait;
    use futures::stream::BoxStream;
    use hermes_core::{LlmProvider, LlmResponse, StreamChunk, ToolSchema, UsageStats};
    use std::sync::Mutex;

    // ---------- helpers ----------

    fn msg(role: MessageRole, content: &str) -> Message {
        Message {
            role,
            content: Some(content.into()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            cache_control: None,
            reasoning_signature: None,
            sent_at: None,
            images: Vec::new(),
            finish_reason: None,
        }
    }

    fn tool_msg(call_id: &str, content: &str) -> Message {
        Message {
            role: MessageRole::Tool,
            content: Some(content.into()),
            tool_calls: None,
            tool_call_id: Some(call_id.into()),
            name: None,
            reasoning_content: None,
            cache_control: None,
            reasoning_signature: None,
            sent_at: None,
            images: Vec::new(),
            finish_reason: None,
        }
    }

    fn assistant_with_tool_call(call_id: &str, name: &str, args: &str) -> Message {
        Message {
            role: MessageRole::Assistant,
            content: Some(String::new()),
            tool_calls: Some(vec![ToolCall {
                id: call_id.into(),
                function: FunctionCall {
                    name: name.into(),
                    arguments: args.into(),
                },
            }]),
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            cache_control: None,
            reasoning_signature: None,
            sent_at: None,
            images: Vec::new(),
            finish_reason: None,
        }
    }

    /// LLM provider that returns a canned summary regardless of input.
    struct CannedSummaryProvider {
        canned: String,
        calls: Mutex<usize>,
        prompt: Mutex<String>,
    }

    impl CannedSummaryProvider {
        fn new(canned: impl Into<String>) -> Arc<Self> {
            Arc::new(Self {
                canned: canned.into(),
                calls: Mutex::new(0),
                prompt: Mutex::default(),
            })
        }
        fn call_count(&self) -> usize {
            *self.calls.lock().unwrap()
        }
        fn last_prompt(&self) -> String {
            self.prompt.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl LlmProvider for CannedSummaryProvider {
        async fn chat_completion(
            &self,
            messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<LlmResponse, AgentError> {
            *self.calls.lock().unwrap() += 1;
            *self.prompt.lock().unwrap() = messages
                .iter()
                .filter_map(|m| m.content.as_deref())
                .collect();
            Ok(LlmResponse {
                message: Message {
                    role: MessageRole::Assistant,
                    content: Some(self.canned.clone()),
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                    reasoning_content: None,
                    cache_control: None,
                    reasoning_signature: None,
                    sent_at: None,
                    images: Vec::new(),
                    finish_reason: None,
                },
                finish_reason: Some("stop".into()),
                model: model.unwrap_or("test").to_string(),
                usage: Some(UsageStats {
                    prompt_tokens: 1,
                    completion_tokens: 1,
                    total_tokens: 2,
                    estimated_cost: None,
                    ..Default::default()
                }),
            })
        }
        fn chat_completion_stream(
            &self,
            _m: &[Message],
            _t: &[ToolSchema],
            _x: Option<u32>,
            _temp: Option<f64>,
            _model: Option<&str>,
            _eb: Option<&serde_json::Value>,
        ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
            Box::pin(futures::stream::empty())
        }
    }

    /// Like `CannedSummaryProvider`, and keeps the text of every prompt it got.
    struct RecordingSummaryProvider {
        canned: String,
        prompts: Mutex<Vec<String>>,
    }

    impl RecordingSummaryProvider {
        fn new(canned: impl Into<String>) -> Arc<Self> {
            Arc::new(Self {
                canned: canned.into(),
                prompts: Mutex::new(Vec::new()),
            })
        }
        fn prompts(&self) -> Vec<String> {
            self.prompts.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl LlmProvider for RecordingSummaryProvider {
        async fn chat_completion(
            &self,
            messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> Result<LlmResponse, AgentError> {
            let prompt = messages
                .iter()
                .filter_map(|m| m.content.as_deref())
                .collect::<Vec<_>>()
                .join("\n");
            self.prompts.lock().unwrap().push(prompt);
            Ok(LlmResponse {
                message: msg(MessageRole::Assistant, &self.canned),
                finish_reason: Some("stop".into()),
                model: model.unwrap_or("test").to_string(),
                usage: None,
            })
        }
        fn chat_completion_stream(
            &self,
            _m: &[Message],
            _t: &[ToolSchema],
            _x: Option<u32>,
            _temp: Option<f64>,
            _model: Option<&str>,
            _eb: Option<&serde_json::Value>,
        ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
            Box::pin(futures::stream::empty())
        }
    }

    /// LLM provider that always returns 402 — exercises the cooldown path.
    struct FailingProvider;
    #[async_trait]
    impl LlmProvider for FailingProvider {
        async fn chat_completion(
            &self,
            _m: &[Message],
            _t: &[ToolSchema],
            _x: Option<u32>,
            _temp: Option<f64>,
            _model: Option<&str>,
            _eb: Option<&serde_json::Value>,
        ) -> Result<LlmResponse, AgentError> {
            Err(AgentError::LlmApi("HTTP 402: insufficient credits".into()))
        }
        fn chat_completion_stream(
            &self,
            _m: &[Message],
            _t: &[ToolSchema],
            _x: Option<u32>,
            _temp: Option<f64>,
            _model: Option<&str>,
            _eb: Option<&serde_json::Value>,
        ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
            Box::pin(futures::stream::empty())
        }
    }

    fn aux_with_provider(provider: Arc<dyn LlmProvider>) -> Arc<AuxiliaryClient> {
        Arc::new(
            AuxiliaryClient::builder()
                .add_candidate(ProviderCandidate::new(
                    AuxiliarySource::Custom,
                    "test-model",
                    provider,
                ))
                .build(),
        )
    }

    fn quiet_config() -> CompressorConfig {
        CompressorConfig {
            quiet_mode: true,
            ..CompressorConfig::default()
        }
    }

    // ---------- prefix normalisation ----------

    #[test]
    fn with_summary_prefix_strips_legacy_prefix() {
        let s = format!("{LEGACY_SUMMARY_PREFIX} hello");
        let out = with_summary_prefix(&s);
        assert!(out.starts_with(SUMMARY_PREFIX));
        assert!(out.ends_with("hello"));
        assert!(!out.contains(LEGACY_SUMMARY_PREFIX));
    }

    #[test]
    fn with_summary_prefix_does_not_double_prefix() {
        let s = format!("{SUMMARY_PREFIX}\nbody");
        let out = with_summary_prefix(&s);
        assert_eq!(out.matches(SUMMARY_PREFIX).count(), 1);
        assert!(out.ends_with("body"));
    }

    #[test]
    fn with_summary_prefix_handles_empty_string() {
        let out = with_summary_prefix("");
        assert_eq!(out, SUMMARY_PREFIX);
    }

    // ---------- threshold + budget ----------

    #[test]
    fn should_compress_respects_threshold() {
        let cfg = CompressorConfig {
            context_length: 1_000_000,
            threshold_percent: 0.5,
            threshold_tokens_cap: 0,
            ..quiet_config()
        };
        let compressor =
            ContextCompressor::new(cfg, aux_with_provider(CannedSummaryProvider::new("x")));
        assert!(!compressor.should_compress(Some(400_000)));
        assert!(compressor.should_compress(Some(500_000)));
        assert!(compressor.should_compress(Some(600_000)));
    }

    fn threshold_for(context_length: u64, threshold_tokens_cap: u64) -> u64 {
        let cfg = CompressorConfig {
            context_length,
            threshold_tokens_cap,
            ..quiet_config()
        };
        ContextCompressor::new(cfg, aux_with_provider(CannedSummaryProvider::new("x")))
            .threshold_tokens()
    }

    #[test]
    fn threshold_is_the_lower_of_the_window_share_and_the_cap() {
        assert_eq!(threshold_for(1_000_000, 100_000), 100_000);
        assert_eq!(threshold_for(1_000_000, 900_000), 500_000);
        assert_eq!(threshold_for(200_000, 100_000), 100_000);
        // Under 512K the share is 0.75.
        assert_eq!(threshold_for(64_000, 100_000), 48_000);
    }

    #[tokio::test]
    async fn the_summary_request_fits_the_window_of_the_summary_model() {
        let provider = CannedSummaryProvider::new("short summary");
        let cfg = CompressorConfig {
            context_length: 1_000_000,
            summary_window: 16_000,
            ..quiet_config()
        };
        let mut compressor = ContextCompressor::new(cfg, aux_with_provider(provider.clone()));
        assert_eq!(compressor.threshold_tokens(), 16_000);
        // 60 messages of 5000 chars: 75000 tokens, far over the summary window.
        let turns: Vec<Message> = (0..60)
            .map(|i| Message::user(format!("turn {i} {}", "x".repeat(5_000))))
            .collect();

        compressor.generate_summary(&turns).await.unwrap();

        let sent = provider.last_prompt();
        assert!(sent.len() / CHARS_PER_TOKEN < 16_000, "{}", sent.len());
        assert!(sent.contains("turn 0 ") && sent.contains("turn 59 "));
    }

    #[test]
    fn zero_cap_leaves_half_the_window() {
        assert_eq!(threshold_for(1_000_000, 0), 500_000);
    }

    #[test]
    fn default_config_has_no_cap() {
        assert_eq!(CompressorConfig::default().threshold_tokens_cap, 0);
    }

    #[test]
    fn log_line_prints_the_real_share_of_the_window() {
        let line = init_log_line(1_000_000, 100_000, 0.20, 20_000);
        assert!(
            line.contains("context_length=1000000 threshold=100000 (10%)"),
            "{line}"
        );
        let line = init_log_line(200_000, 100_000, 0.20, 20_000);
        assert!(line.contains("threshold=100000 (50%)"), "{line}");
    }

    #[test]
    fn tail_budget_follows_the_capped_threshold() {
        let cfg = CompressorConfig {
            context_length: 1_000_000,
            threshold_tokens_cap: 100_000,
            ..quiet_config()
        };
        let compressor =
            ContextCompressor::new(cfg, aux_with_provider(CannedSummaryProvider::new("x")));
        assert_eq!(compressor.tail_token_budget, 20_000);
    }

    #[test]
    fn budget_clamped_between_min_and_ceiling() {
        let cfg = CompressorConfig {
            context_length: 1_000_000,
            ..quiet_config()
        };
        let compressor =
            ContextCompressor::new(cfg, aux_with_provider(CannedSummaryProvider::new("x")));
        let big = vec![msg(MessageRole::User, &"x".repeat(10_000_000))];
        let budget = compressor.compute_summary_budget(&big);
        assert!(budget <= SUMMARY_TOKENS_CEILING);
        assert!(budget >= MIN_SUMMARY_TOKENS);
    }

    // ---------- tool-output pruning ----------

    #[test]
    fn prune_replaces_old_oversized_tool_outputs_only() {
        let cfg = quiet_config();
        let compressor =
            ContextCompressor::new(cfg, aux_with_provider(CannedSummaryProvider::new("x")));

        let mut messages = vec![
            msg(MessageRole::System, "sys"),
            msg(MessageRole::User, "hi"),
            assistant_with_tool_call("c1", "shell", "ls"),
            tool_msg("c1", &"a".repeat(500)), // old & big — should prune
            assistant_with_tool_call("c2", "shell", "pwd"),
            tool_msg("c2", "tiny"), // old but small — keep
            assistant_with_tool_call("c3", "shell", "echo"),
            tool_msg("c3", &"b".repeat(800)), // recent — keep
        ];
        // Add tail messages to push the first three tool calls out of the
        // protected zone.
        for i in 0..40 {
            messages.push(msg(MessageRole::User, &format!("t{i}")));
        }

        let (out, pruned) = compressor.prune_old_tool_results(&messages, 20, None);
        assert!(pruned >= 1);
        assert_eq!(
            out[3].content.as_deref(),
            Some(PRUNED_TOOL_PLACEHOLDER),
            "first oversized tool output should be pruned"
        );
        assert_eq!(
            out[5].content.as_deref(),
            Some("tiny"),
            "small tool output kept verbatim"
        );
    }

    // ---------- serialisation ----------

    #[test]
    fn serialize_includes_tool_call_arguments() {
        let cfg = quiet_config();
        let compressor =
            ContextCompressor::new(cfg, aux_with_provider(CannedSummaryProvider::new("x")));
        let turns = vec![
            msg(MessageRole::User, "do thing"),
            assistant_with_tool_call("c1", "fs_write", r#"{"path":"a.txt"}"#),
            tool_msg("c1", "ok"),
        ];
        let block = compressor.serialize_for_summary(&turns);
        assert!(block.contains("[USER]: do thing"));
        assert!(block.contains("fs_write"));
        assert!(block.contains("a.txt"));
        assert!(block.contains("[TOOL RESULT c1]: ok"));
    }

    #[test]
    fn serialize_cuts_russian_tool_arguments_on_a_char_boundary() {
        let cfg = quiet_config();
        let compressor =
            ContextCompressor::new(cfg, aux_with_provider(CannedSummaryProvider::new("x")));
        // One ASCII byte shifts every Cyrillic letter to an odd offset, so byte
        // TOOL_ARGS_HEAD (even) falls inside a two-byte letter.
        let args = format!("a{}", "я".repeat(TOOL_ARGS_MAX));
        assert!(args.len() > TOOL_ARGS_MAX);
        assert!(!args.is_char_boundary(TOOL_ARGS_HEAD));
        let turns = vec![assistant_with_tool_call("c1", "fs_write", &args)];
        let block = compressor.serialize_for_summary(&turns);
        let kept = "я".repeat(TOOL_ARGS_HEAD / 2 - 1);
        assert!(block.contains(&format!("fs_write(a{kept}")));
        assert!(block.contains("я...)"));
        assert!(!block.contains(&"я".repeat(TOOL_ARGS_HEAD / 2 + 2)));
    }

    #[test]
    fn serialize_truncates_oversized_content() {
        let cfg = quiet_config();
        let compressor =
            ContextCompressor::new(cfg, aux_with_provider(CannedSummaryProvider::new("x")));
        let huge = "x".repeat(20_000);
        let turns = vec![msg(MessageRole::User, &huge)];
        let block = compressor.serialize_for_summary(&turns);
        assert!(block.contains("...[truncated]..."));
        assert!(block.len() < huge.len());
    }

    // ---------- generate_summary ----------

    #[tokio::test]
    async fn generate_summary_succeeds_and_records_iteration() {
        let provider = CannedSummaryProvider::new("Goal: build it.");
        let aux = aux_with_provider(provider.clone());
        let mut compressor = ContextCompressor::new(quiet_config(), aux);

        let turns = vec![msg(MessageRole::User, "first turn")];
        let s1 = compressor.generate_summary(&turns).await.unwrap().unwrap();
        assert!(s1.starts_with(SUMMARY_PREFIX));
        assert!(s1.ends_with("Goal: build it."));
        assert_eq!(provider.call_count(), 1);

        // Second call should reuse the previous summary as context.
        let s2 = compressor.generate_summary(&turns).await.unwrap().unwrap();
        assert!(s2.contains("Goal: build it."));
        assert_eq!(provider.call_count(), 2);
    }

    #[tokio::test]
    async fn generate_summary_arms_cooldown_on_failure() {
        let aux = aux_with_provider(Arc::new(FailingProvider));
        let mut compressor = ContextCompressor::new(quiet_config(), aux);
        let turns = vec![msg(MessageRole::User, "x")];
        let err = compressor.generate_summary(&turns).await.unwrap_err();
        assert!(matches!(err, CompressionError::Auxiliary(_)));
        // Second call within cooldown window short-circuits.
        let err2 = compressor.generate_summary(&turns).await.unwrap_err();
        assert!(matches!(err2, CompressionError::CooldownActive(_)));
    }

    // ---------- sanitiser ----------

    #[test]
    fn sanitiser_removes_orphaned_tool_results() {
        let cfg = quiet_config();
        let compressor =
            ContextCompressor::new(cfg, aux_with_provider(CannedSummaryProvider::new("x")));
        let messages = vec![
            msg(MessageRole::System, "sys"),
            msg(MessageRole::User, "hi"),
            tool_msg("orphan", "leftover"),
            msg(MessageRole::Assistant, "done"),
        ];
        let out = compressor.sanitize_tool_pairs(messages);
        assert!(!out
            .iter()
            .any(|m| m.tool_call_id.as_deref() == Some("orphan")));
    }

    #[test]
    fn sanitiser_inserts_stub_for_missing_results() {
        let cfg = quiet_config();
        let compressor =
            ContextCompressor::new(cfg, aux_with_provider(CannedSummaryProvider::new("x")));
        let messages = vec![
            msg(MessageRole::System, "sys"),
            msg(MessageRole::User, "hi"),
            assistant_with_tool_call("c1", "shell", "ls"),
            // no tool result
            msg(MessageRole::User, "next?"),
        ];
        let out = compressor.sanitize_tool_pairs(messages);
        let stub = out
            .iter()
            .find(|m| m.tool_call_id.as_deref() == Some("c1") && m.role == MessageRole::Tool)
            .expect("expected stub tool result");
        assert!(stub
            .content
            .as_deref()
            .unwrap_or_default()
            .contains("Result from earlier conversation"));
    }

    // ---------- boundary alignment ----------

    #[test]
    fn sanitiser_drops_result_that_precedes_its_call() {
        let cfg = quiet_config();
        let compressor =
            ContextCompressor::new(cfg, aux_with_provider(CannedSummaryProvider::new("x")));
        let messages = vec![
            msg(MessageRole::System, "sys"),
            tool_msg("c1", "early result"),
            assistant_with_tool_call("c1", "shell", "ls"),
            msg(MessageRole::User, "next?"),
        ];
        let out = compressor.sanitize_tool_pairs(messages);
        let call_pos = out
            .iter()
            .position(|m| m.role == MessageRole::Assistant)
            .expect("assistant call kept");
        let result_pos = out
            .iter()
            .position(|m| m.role == MessageRole::Tool)
            .expect("a result for c1 is present");
        assert!(call_pos < result_pos, "result must come after its call");
        assert_eq!(
            out[result_pos].content.as_deref(),
            Some("[Result from earlier conversation — see context summary above]"),
            "the early result is replaced by a stub"
        );
    }

    #[test]
    fn free_sanitiser_keeps_valid_pairs_in_place() {
        let messages = vec![
            msg(MessageRole::System, "sys"),
            msg(MessageRole::User, "hi"),
            assistant_with_tool_call("c1", "shell", "ls"),
            tool_msg("c1", "ok"),
            msg(MessageRole::Assistant, "done"),
        ];
        let out = sanitize_tool_pairs(messages.clone());
        assert_eq!(out, messages);
    }

    #[test]
    fn free_sanitiser_moves_displaced_result_next_to_its_call() {
        let messages = vec![
            msg(MessageRole::User, "hi"),
            assistant_with_tool_call("c1", "shell", "ls"),
            msg(MessageRole::User, "interjection"),
            tool_msg("c1", "late result"),
        ];
        let out = sanitize_tool_pairs(messages);
        assert_eq!(out.len(), 4);
        assert_eq!(out[1].role, MessageRole::Assistant);
        assert_eq!(out[2].role, MessageRole::Tool);
        assert_eq!(out[2].content.as_deref(), Some("late result"));
        assert_eq!(out[3].content.as_deref(), Some("interjection"));
    }

    #[test]
    fn free_sanitiser_drops_leading_orphan_and_result_without_id() {
        let mut no_id = tool_msg("x", "no id");
        no_id.tool_call_id = None;
        let messages = vec![
            tool_msg("gone", "orphan at the start"),
            no_id,
            msg(MessageRole::User, "hi"),
        ];
        let out = sanitize_tool_pairs(messages);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].role, MessageRole::User);
    }

    // ---------- boundary alignment ----------

    #[test]
    fn align_forward_skips_orphan_tool_messages() {
        let cfg = quiet_config();
        let compressor =
            ContextCompressor::new(cfg, aux_with_provider(CannedSummaryProvider::new("x")));
        let messages = vec![
            tool_msg("c1", "x"),
            tool_msg("c2", "y"),
            msg(MessageRole::User, "real"),
        ];
        assert_eq!(compressor.align_boundary_forward(&messages, 0), 2);
    }

    #[test]
    fn align_backward_pulls_to_parent_assistant() {
        let cfg = quiet_config();
        let compressor =
            ContextCompressor::new(cfg, aux_with_provider(CannedSummaryProvider::new("x")));
        let messages = vec![
            msg(MessageRole::User, "hi"),
            assistant_with_tool_call("c1", "shell", "ls"),
            tool_msg("c1", "ok"),
            msg(MessageRole::User, "next"),
        ];
        // Boundary at idx=3 (the trailing user message) should pull back to
        // the parent assistant (idx=1) so the assistant + tool_result group
        // is summarised atomically.
        assert_eq!(compressor.align_boundary_backward(&messages, 3), 1);
    }

    #[test]
    fn align_backward_is_noop_when_idx_at_end() {
        let cfg = quiet_config();
        let compressor =
            ContextCompressor::new(cfg, aux_with_provider(CannedSummaryProvider::new("x")));
        let messages = vec![
            msg(MessageRole::User, "hi"),
            assistant_with_tool_call("c1", "shell", "ls"),
            tool_msg("c1", "ok"),
        ];
        // idx == messages.len() — Python parity: early return without alignment.
        assert_eq!(compressor.align_boundary_backward(&messages, 3), 3);
    }

    // ---------- end-to-end compress() ----------

    #[tokio::test]
    async fn compress_short_conversation_is_noop() {
        let provider = CannedSummaryProvider::new("ignored");
        let aux = aux_with_provider(provider.clone());
        let cfg = CompressorConfig {
            protect_first_n: 3,
            protect_last_n: 20,
            ..quiet_config()
        };
        let mut compressor = ContextCompressor::new(cfg, aux);
        let messages = vec![
            msg(MessageRole::System, "sys"),
            msg(MessageRole::User, "a"),
            msg(MessageRole::Assistant, "b"),
        ];
        let out = compressor.compress(messages.clone(), Some(50_000)).await;
        assert_eq!(out.len(), messages.len());
        assert_eq!(provider.call_count(), 0);
    }

    #[tokio::test]
    async fn compress_long_conversation_emits_summary_and_keeps_tail() {
        let provider = CannedSummaryProvider::new("Goal: keep going.");
        let aux = aux_with_provider(provider.clone());
        let cfg = CompressorConfig {
            context_length: 20_000,
            threshold_percent: 0.5,
            protect_first_n: 2,
            protect_last_n: 5,
            ..quiet_config()
        };
        let mut compressor = ContextCompressor::new(cfg, aux);

        let mut messages = vec![
            msg(MessageRole::System, "sys"),
            msg(MessageRole::User, "kickoff"),
        ];
        // 30 medium turns to push over the threshold.
        for i in 0..30 {
            messages.push(msg(
                if i % 2 == 0 {
                    MessageRole::User
                } else {
                    MessageRole::Assistant
                },
                &format!("turn {i}: {}", "x".repeat(800)),
            ));
        }
        // Final 5 short tail turns.
        for i in 0..5 {
            messages.push(msg(MessageRole::User, &format!("tail {i}")));
        }

        let original_len = messages.len();
        let out = compressor.compress(messages, Some(80_000)).await;
        assert!(out.len() < original_len, "compressed list should shrink");
        assert!(provider.call_count() >= 1, "auxiliary summariser invoked");
        assert!(
            out.iter()
                .any(|m| m.content.as_deref().unwrap_or("").contains(SUMMARY_PREFIX)),
            "summary banner should be present"
        );
        // Tail preserved verbatim.
        let last = out.last().unwrap();
        assert_eq!(last.content.as_deref(), Some("tail 4"));
    }

    #[tokio::test]
    async fn compress_falls_back_to_static_marker_on_summary_failure() {
        let aux = aux_with_provider(Arc::new(FailingProvider));
        let cfg = CompressorConfig {
            context_length: 10_000,
            threshold_percent: 0.5,
            protect_first_n: 1,
            protect_last_n: 3,
            ..quiet_config()
        };
        let mut compressor = ContextCompressor::new(cfg, aux);

        let mut messages = vec![msg(MessageRole::System, "sys")];
        for i in 0..30 {
            messages.push(msg(
                if i % 2 == 0 {
                    MessageRole::User
                } else {
                    MessageRole::Assistant
                },
                &format!("turn {i}: {}", "y".repeat(400)),
            ));
        }
        let out = compressor.compress(messages, Some(60_000)).await;
        let banner = out
            .iter()
            .find_map(|m| {
                let content = m.content.as_deref()?;
                if content.contains("Summary generation was unavailable") {
                    Some(content)
                } else {
                    None
                }
            })
            .expect("static fallback banner missing");
        assert!(banner.contains(SUMMARY_PREFIX));
    }

    fn long_history(turn_chars: usize) -> Vec<Message> {
        let mut messages = vec![msg(MessageRole::System, "sys prompt")];
        for i in 0..30 {
            messages.push(msg(
                if i % 2 == 0 {
                    MessageRole::User
                } else {
                    MessageRole::Assistant
                },
                &format!("turn {i}: {}", "z".repeat(turn_chars)),
            ));
        }
        messages
    }

    fn small_window_config() -> CompressorConfig {
        CompressorConfig {
            context_length: 10_000,
            threshold_percent: 0.5,
            protect_first_n: 1,
            protect_last_n: 3,
            ..quiet_config()
        }
    }

    #[tokio::test]
    async fn compress_checked_keeps_history_on_summary_failure() {
        let provider = Arc::new(FailingProvider);
        let mut compressor =
            ContextCompressor::new(small_window_config(), aux_with_provider(provider));
        let messages = long_history(400);

        let err = compressor
            .compress_checked(messages.clone(), Some(60_000))
            .await
            .expect_err("auxiliary failure must be reported");

        assert!(matches!(err, CompressionError::Auxiliary(_)), "got {err:?}");
        assert_eq!(compressor.compression_count(), 0, "nothing was compacted");
        // The caller still owns `messages`: a failed pass inserts no marker.
        assert!(!messages.iter().any(|m| m
            .content
            .as_deref()
            .unwrap_or("")
            .contains("Summary generation was unavailable")));
    }

    #[tokio::test]
    async fn compress_checked_reports_cooldown_after_failure() {
        let mut compressor = ContextCompressor::new(
            CompressorConfig {
                quiet_mode: false,
                ..small_window_config()
            },
            aux_with_provider(Arc::new(FailingProvider)),
        );
        let messages = long_history(400);
        let _ = compressor
            .compress_checked(messages.clone(), Some(60_000))
            .await;
        let (result, log) = crate::agent_loop::stream_interrupt_tests::logged(
            compressor.compress_checked(messages, Some(60_000)),
        )
        .await;
        let err = result.expect_err("cooldown must be reported");
        assert!(
            matches!(err, CompressionError::CooldownActive(_)),
            "got {err:?}"
        );
        assert_eq!(log, "", "nothing is compressed, so no line says it is");
    }

    #[tokio::test]
    async fn compress_summary_is_user_message_and_system_text_is_unchanged() {
        let provider = CannedSummaryProvider::new("Goal: keep going.");
        let mut compressor =
            ContextCompressor::new(small_window_config(), aux_with_provider(provider));
        let messages = long_history(400);

        let out = compressor
            .compress_checked(messages.clone(), Some(60_000))
            .await
            .expect("summary succeeds");

        // System text is byte for byte the same: the prompt cache lives on it.
        assert_eq!(out[0].role, MessageRole::System);
        assert_eq!(out[0].content, messages[0].content);
        // The summary follows the head as a user message with the prefix.
        assert_eq!(out[1].role, MessageRole::User);
        let body = out[1].content.as_deref().unwrap_or("");
        assert!(body.starts_with(SUMMARY_PREFIX), "got: {body}");
        assert!(body.contains("Goal: keep going."));
        // No other system message appears.
        assert_eq!(
            out.iter().filter(|m| m.role == MessageRole::System).count(),
            1
        );
        assert!(out.len() < messages.len());
    }

    #[tokio::test]
    async fn compress_lenient_fallback_marker_is_also_a_user_message() {
        let mut compressor = ContextCompressor::new(
            small_window_config(),
            aux_with_provider(Arc::new(FailingProvider)),
        );
        let out = compressor.compress(long_history(400), Some(60_000)).await;
        let marker = out
            .iter()
            .find(|m| {
                m.content
                    .as_deref()
                    .unwrap_or("")
                    .contains("Summary generation was unavailable")
            })
            .expect("fallback marker");
        assert_eq!(marker.role, MessageRole::User);
        assert_eq!(out[0].content.as_deref(), Some("sys prompt"));
    }

    #[tokio::test]
    async fn compress_keeps_tool_call_with_results_and_starts_tail_on_no_tool() {
        let provider = CannedSummaryProvider::new("Goal: keep going.");
        let mut compressor =
            ContextCompressor::new(small_window_config(), aux_with_provider(provider));
        let mut messages = long_history(400);
        // Tail: an assistant call with two parallel results, then a reply.
        messages.push(msg(MessageRole::User, "read two files"));
        messages.push(Message {
            role: MessageRole::Assistant,
            content: None,
            tool_calls: Some(vec![
                ToolCall {
                    id: "ta".into(),
                    function: FunctionCall {
                        name: "read_file".into(),
                        arguments: "{}".into(),
                    },
                },
                ToolCall {
                    id: "tb".into(),
                    function: FunctionCall {
                        name: "read_file".into(),
                        arguments: "{}".into(),
                    },
                },
            ]),
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            cache_control: None,
            reasoning_signature: None,
            sent_at: None,
            images: Vec::new(),
            finish_reason: None,
        });
        messages.push(tool_msg("ta", "a body"));
        messages.push(tool_msg("tb", "b body"));
        messages.push(msg(MessageRole::Assistant, "done"));

        let out = compressor
            .compress_checked(messages, Some(60_000))
            .await
            .expect("summary succeeds");

        // First message after the summary is not a tool result.
        assert_ne!(out[2].role, MessageRole::Tool);
        let call_ids: Vec<&str> = out
            .iter()
            .flat_map(|m| m.tool_calls.iter().flatten())
            .map(|tc| tc.id.as_str())
            .collect();
        let result_ids: Vec<&str> = out
            .iter()
            .filter(|m| m.role == MessageRole::Tool)
            .filter_map(|m| m.tool_call_id.as_deref())
            .collect();
        assert_eq!(call_ids, result_ids);
    }

    #[tokio::test]
    async fn compress_pre_compress_note_goes_into_prompt_not_history() {
        struct EchoPromptProvider {
            prompts: Mutex<Vec<String>>,
        }
        #[async_trait]
        impl LlmProvider for EchoPromptProvider {
            async fn chat_completion(
                &self,
                messages: &[Message],
                _t: &[ToolSchema],
                _x: Option<u32>,
                _temp: Option<f64>,
                _model: Option<&str>,
                _eb: Option<&serde_json::Value>,
            ) -> Result<LlmResponse, AgentError> {
                self.prompts.lock().unwrap().push(
                    messages
                        .iter()
                        .filter_map(|m| m.content.clone())
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
                Ok(LlmResponse {
                    message: Message {
                        role: MessageRole::Assistant,
                        content: Some("Goal: x".into()),
                        tool_calls: None,
                        tool_call_id: None,
                        name: None,
                        reasoning_content: None,
                        cache_control: None,
                        reasoning_signature: None,
                        sent_at: None,
                        images: Vec::new(),
                        finish_reason: None,
                    },
                    finish_reason: Some("stop".into()),
                    model: "test".into(),
                    usage: None,
                })
            }
            fn chat_completion_stream(
                &self,
                _m: &[Message],
                _t: &[ToolSchema],
                _x: Option<u32>,
                _temp: Option<f64>,
                _model: Option<&str>,
                _eb: Option<&serde_json::Value>,
            ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
                Box::pin(futures::stream::empty())
            }
        }

        let provider = Arc::new(EchoPromptProvider {
            prompts: Mutex::new(Vec::new()),
        });
        let mut compressor =
            ContextCompressor::new(small_window_config(), aux_with_provider(provider.clone()));
        compressor.set_pre_compress_note(Some("remember: the deploy key is rotated".into()));
        let out = compressor
            .compress_checked(long_history(400), Some(60_000))
            .await
            .expect("summary succeeds");

        let prompts = provider.prompts.lock().unwrap().clone();
        assert_eq!(prompts.len(), 1);
        assert!(prompts[0].contains("remember: the deploy key is rotated"));
        assert!(!out.iter().any(|m| m
            .content
            .as_deref()
            .unwrap_or("")
            .contains("deploy key is rotated")));
    }

    // ---------- gate against endless compaction ----------

    #[tokio::test]
    async fn two_ineffective_passes_pause_the_automatic_pass_until_one_probe() {
        let mut compressor = ContextCompressor::new(
            small_window_config(),
            aux_with_provider(CannedSummaryProvider::new("Goal: x")),
        );
        let over = compressor.threshold_tokens() + 4_000;
        let t0 = Instant::now();
        assert_eq!(compressor.automatic_gate(t0), AutomaticGate::Open);

        // Pass 1, then a real prompt that still meets the threshold: strike 1.
        compressor
            .compress_checked(long_history(400), None)
            .await
            .expect("pass 1");
        compressor.record_real_prompt(over, 0);
        assert_eq!(compressor.automatic_gate(t0), AutomaticGate::Open);

        // Pass 2, same verdict: strike 2, the pause starts and says so once.
        compressor
            .compress_checked(long_history(400), None)
            .await
            .expect("pass 2");
        compressor.record_real_prompt(over, 0);
        let announce = AutomaticGate::Blocked { announce: true };
        let silent = AutomaticGate::Blocked { announce: false };
        assert_eq!(compressor.automatic_gate(t0), announce);
        assert_eq!(
            compressor.automatic_gate(t0 + Duration::from_secs(1)),
            silent
        );
        assert_eq!(
            compressor.automatic_gate(t0 + Duration::from_secs(299)),
            silent
        );

        // After 300 s one probe runs; when it is ineffective too, the pause
        // starts again and announces again.
        let later = t0 + Duration::from_secs(301);
        assert_eq!(compressor.automatic_gate(later), AutomaticGate::Open);
        compressor
            .compress_checked(long_history(400), None)
            .await
            .expect("probe");
        compressor.record_real_prompt(over, 0);
        assert_eq!(compressor.automatic_gate(later), announce);
        assert_eq!(compressor.automatic_gate(later), silent);
    }

    #[tokio::test]
    async fn a_real_prompt_below_the_threshold_clears_the_strikes() {
        let mut compressor = ContextCompressor::new(
            small_window_config(),
            aux_with_provider(CannedSummaryProvider::new("Goal: x")),
        );
        let over = compressor.threshold_tokens() + 1;
        let now = Instant::now();
        for _ in 0..2 {
            compressor
                .compress_checked(long_history(400), None)
                .await
                .expect("pass");
            compressor.record_real_prompt(over, 0);
        }
        assert_ne!(compressor.automatic_gate(now), AutomaticGate::Open);

        compressor.record_real_prompt(compressor.threshold_tokens() - 1, 0);

        assert_eq!(compressor.automatic_gate(now), AutomaticGate::Open);
        // A size over the threshold without a pass before it is no strike.
        compressor.record_real_prompt(over, 0);
        compressor.record_real_prompt(over, 0);
        assert_eq!(compressor.automatic_gate(now), AutomaticGate::Open);
    }

    // ---------- size of the next request ----------

    #[test]
    fn next_request_size_adds_the_history_growth_and_compaction_keeps_the_constant_part() {
        let mut compressor = ContextCompressor::new(
            small_window_config(),
            aux_with_provider(CannedSummaryProvider::new("x")),
        );
        // No response yet: only the history is known.
        assert_eq!(compressor.estimated_prompt_tokens(7_000), 7_000);

        // 30K real prompt for 20K of history: 10K is the constant part.
        compressor.record_real_prompt(30_000, 20_000);
        assert_eq!(compressor.estimated_prompt_tokens(25_000), 35_000);
        assert_eq!(
            compressor.estimated_prompt_tokens(15_000),
            30_000,
            "a smaller estimate never lowers the real size"
        );

        // The pass drops 20K of 25K: the constant part and 5K remain.
        compressor.note_compacted(25_000, 5_000);
        assert_eq!(compressor.last_prompt_tokens(), 15_000);
        assert_eq!(compressor.estimated_prompt_tokens(6_000), 16_000);
    }

    // ---------- the current user request ----------

    /// A user request, then `pairs` tool calls with big results.
    fn request_then_tool_loop(request: &str, pairs: usize) -> Vec<Message> {
        let mut messages = vec![
            msg(MessageRole::System, "sys prompt"),
            msg(MessageRole::User, "старый вопрос"),
            msg(MessageRole::Assistant, "старый ответ"),
            msg(MessageRole::User, request),
        ];
        for i in 0..pairs {
            let id = format!("call_{i}");
            messages.push(assistant_with_tool_call(&id, "read_file", "{}"));
            messages.push(tool_msg(&id, &"z".repeat(2_000)));
        }
        messages
    }

    fn summary_text(out: &[Message]) -> &str {
        out.iter()
            .filter_map(|m| m.content.as_deref())
            .find(|c| c.starts_with(SUMMARY_PREFIX))
            .expect("summary message")
    }

    #[tokio::test]
    async fn summary_carries_the_latest_user_request_verbatim() {
        let request = "Перепиши модуль оплаты и добавь тесты на возврат";
        let mut compressor = ContextCompressor::new(
            small_window_config(),
            aux_with_provider(CannedSummaryProvider::new("Goal: paraphrase")),
        );

        let out = compressor
            .compress_checked(request_then_tool_loop(request, 12), None)
            .await
            .expect("summary succeeds");

        assert!(
            !out.iter().any(|m| m.content.as_deref() == Some(request)),
            "the request itself was summarized away"
        );
        let summary = summary_text(&out);
        assert!(
            summary.ends_with(&format!("{LATEST_REQUEST_HEADER}\n{request}")),
            "got: {summary}"
        );
        assert!(summary.contains("Goal: paraphrase"));
    }

    #[tokio::test]
    async fn latest_user_request_is_cut_to_the_tail_budget_on_a_char_boundary() {
        let request = "я".repeat(10_000);
        let mut compressor = ContextCompressor::new(
            small_window_config(),
            aux_with_provider(CannedSummaryProvider::new("Goal: x")),
        );
        let limit = compressor.tail_token_budget as usize * CHARS_PER_TOKEN;

        let out = compressor
            .compress_checked(request_then_tool_loop(&request, 12), None)
            .await
            .expect("summary succeeds");

        let summary = summary_text(&out);
        let copied = summary
            .split_once(&format!("{LATEST_REQUEST_HEADER}\n"))
            .expect("header")
            .1;
        assert!(copied.len() <= limit + 1, "{} > {limit}", copied.len());
        assert!(copied.len() >= limit - 1);
        assert!(copied.chars().all(|c| c == 'я'));
    }

    #[tokio::test]
    async fn latest_user_request_is_not_repeated_when_it_stays_in_the_tail() {
        let mut messages = request_then_tool_loop("старый запрос", 12);
        messages.push(msg(MessageRole::User, "Последний запрос в хвосте"));
        let mut compressor = ContextCompressor::new(
            small_window_config(),
            aux_with_provider(CannedSummaryProvider::new("Goal: x")),
        );

        let out = compressor
            .compress_checked(messages, None)
            .await
            .expect("summary succeeds");

        assert!(!summary_text(&out).contains(LATEST_REQUEST_HEADER));
        assert_eq!(
            out.last().and_then(|m| m.content.as_deref()),
            Some("Последний запрос в хвосте")
        );
    }

    #[tokio::test]
    async fn an_earlier_summary_message_is_not_taken_for_the_user_request() {
        let request = "Проверь миграцию базы";
        let mut messages = request_then_tool_loop(request, 30);
        // An earlier compaction left a summary after the request.
        messages.insert(
            4,
            msg(MessageRole::User, &format!("{SUMMARY_PREFIX}\nGoal: old")),
        );
        let mut compressor = ContextCompressor::new(
            small_window_config(),
            aux_with_provider(CannedSummaryProvider::new("Goal: x")),
        );

        let out = compressor
            .compress_checked(messages, None)
            .await
            .expect("summary succeeds");

        assert!(
            summary_text(&out).ends_with(&format!("{LATEST_REQUEST_HEADER}\n{request}")),
            "got: {}",
            summary_text(&out)
        );
    }

    #[tokio::test]
    async fn the_request_survives_a_second_compaction_of_one_tool_loop() {
        let request = "Перепиши модуль оплаты и добавь тесты на возврат";
        let mut compressor = ContextCompressor::new(
            small_window_config(),
            aux_with_provider(CannedSummaryProvider::new("Goal: x")),
        );
        let mut messages = compressor
            .compress_checked(request_then_tool_loop(request, 30), None)
            .await
            .expect("pass 1");
        assert!(summary_text(&messages).ends_with(&format!("{LATEST_REQUEST_HEADER}\n{request}")));
        // The loop goes on: the request now lives only inside the summary.
        for i in 100..130 {
            let id = format!("call_{i}");
            messages.push(assistant_with_tool_call(&id, "read_file", "{}"));
            messages.push(tool_msg(&id, &"z".repeat(2_000)));
        }

        let out = compressor
            .compress_checked(messages, None)
            .await
            .expect("pass 2");

        assert_eq!(compressor.compression_count(), 2);
        let summary = summary_text(&out);
        assert!(
            summary.ends_with(&format!("{LATEST_REQUEST_HEADER}\n{request}")),
            "got: {summary}"
        );
        assert_eq!(summary.matches(LATEST_REQUEST_HEADER).count(), 1);
    }

    #[tokio::test]
    async fn a_real_user_message_after_the_summary_wins_over_the_carried_request() {
        let mut compressor = ContextCompressor::new(
            small_window_config(),
            aux_with_provider(CannedSummaryProvider::new("Goal: x")),
        );
        let mut messages = compressor
            .compress_checked(request_then_tool_loop("Первая задача", 30), None)
            .await
            .expect("pass 1");
        messages.push(msg(MessageRole::User, "Вторая задача"));
        for i in 100..130 {
            let id = format!("call_{i}");
            messages.push(assistant_with_tool_call(&id, "read_file", "{}"));
            messages.push(tool_msg(&id, &"z".repeat(2_000)));
        }

        let out = compressor
            .compress_checked(messages, None)
            .await
            .expect("pass 2");

        let summary = summary_text(&out);
        assert!(
            summary.ends_with(&format!("{LATEST_REQUEST_HEADER}\nВторая задача")),
            "got: {summary}"
        );
        assert_eq!(summary.matches(LATEST_REQUEST_HEADER).count(), 1);
        assert!(!summary.contains("Первая задача"));
    }

    #[tokio::test]
    async fn the_summary_model_never_sees_the_latest_request_block() {
        let request = "Перепиши модуль оплаты и добавь тесты на возврат";
        let provider = RecordingSummaryProvider::new("Goal: first summary body");
        let mut compressor =
            ContextCompressor::new(small_window_config(), aux_with_provider(provider.clone()));
        let mut messages = compressor
            .compress_checked(request_then_tool_loop(request, 30), None)
            .await
            .expect("pass 1");
        assert!(summary_text(&messages).contains(LATEST_REQUEST_HEADER));
        for i in 100..130 {
            let id = format!("call_{i}");
            messages.push(assistant_with_tool_call(&id, "read_file", "{}"));
            messages.push(tool_msg(&id, &"z".repeat(2_000)));
        }

        let out = compressor
            .compress_checked(messages, None)
            .await
            .expect("pass 2");

        let prompts = provider.prompts();
        assert_eq!(prompts.len(), 2);
        let (_, new_turns) = prompts[1]
            .split_once("NEW TURNS TO INCORPORATE:")
            .expect("update prompt on the second pass");
        assert!(
            new_turns.contains("Goal: first summary body"),
            "the old summary text stays in the turns: {new_turns}"
        );
        assert!(
            !prompts[1].contains(LATEST_REQUEST_HEADER) && !prompts[1].contains(request),
            "the block leaked into the prompt: {}",
            prompts[1]
        );
        // The carried request itself still comes from the original messages.
        assert!(summary_text(&out).ends_with(&format!("{LATEST_REQUEST_HEADER}\n{request}")));
    }

    #[tokio::test]
    async fn a_summary_answer_with_the_header_inside_keeps_the_text_after_it() {
        let request = "Проверь миграцию базы";
        let answer = format!(
            "## Goal\nx\n\n{LATEST_REQUEST_HEADER}\ncopied by the model\n\n## Progress\nstep done\n\n## Next\nstep two"
        );
        let mut compressor = ContextCompressor::new(
            small_window_config(),
            aux_with_provider(CannedSummaryProvider::new(answer)),
        );

        let out = compressor
            .compress_checked(request_then_tool_loop(request, 12), None)
            .await
            .expect("summary succeeds");

        let summary = summary_text(&out);
        assert!(summary.contains("## Progress\nstep done"), "got: {summary}");
        assert!(summary.contains("## Next\nstep two"), "got: {summary}");
        assert!(
            summary.ends_with(&format!("{LATEST_REQUEST_HEADER}\n{request}")),
            "got: {summary}"
        );
    }

    #[tokio::test]
    async fn a_header_written_by_the_summary_model_does_not_break_the_next_pass() {
        let request = "Проверь миграцию базы";
        let answer = format!(
            "## Goal\nx\n\n{LATEST_REQUEST_HEADER}\ncopied by the model\n\n## Progress\nstep done\n\n## Next\nstep two"
        );
        let provider = RecordingSummaryProvider::new(answer);
        let mut compressor =
            ContextCompressor::new(small_window_config(), aux_with_provider(provider.clone()));
        let mut messages = compressor
            .compress_checked(request_then_tool_loop(request, 30), None)
            .await
            .expect("pass 1");
        assert_eq!(
            summary_text(&messages)
                .matches(LATEST_REQUEST_HEADER)
                .count(),
            1,
            "the model's own header must not stay next to the carried block"
        );
        for i in 100..130 {
            let id = format!("call_{i}");
            messages.push(assistant_with_tool_call(&id, "read_file", "{}"));
            messages.push(tool_msg(&id, &"z".repeat(2_000)));
        }

        let out = compressor
            .compress_checked(messages, None)
            .await
            .expect("pass 2");

        let prompts = provider.prompts();
        assert_eq!(prompts.len(), 2);
        let (_, new_turns) = prompts[1]
            .split_once("NEW TURNS TO INCORPORATE:")
            .expect("update prompt on the second pass");
        assert!(
            new_turns.contains("step done"),
            "the text after the model's header was cut from the turns: {new_turns}"
        );
        let summary = summary_text(&out);
        assert_eq!(summary.matches(LATEST_REQUEST_HEADER).count(), 1);
        let carried = summary
            .split_once(&format!("{LATEST_REQUEST_HEADER}\n"))
            .expect("header")
            .1;
        assert_eq!(carried, request, "got: {summary}");
    }

    #[tokio::test]
    async fn a_summary_answer_with_only_the_header_words_is_an_empty_summary() {
        let request = "Проверь миграцию базы";
        let mut compressor = ContextCompressor::new(
            small_window_config(),
            aux_with_provider(CannedSummaryProvider::new(LATEST_REQUEST_HEADER)),
        );
        let messages = request_then_tool_loop(request, 12);

        let err = compressor
            .compress_checked(messages.clone(), None)
            .await
            .expect_err("the header alone is no summary");

        assert!(matches!(err, CompressionError::EmptySummary), "got {err:?}");
        assert_eq!(compressor.compression_count(), 0, "nothing was compacted");
        assert!(
            compressor.previous_summary.is_none(),
            "an empty answer is no previous summary"
        );
        assert_eq!(messages, request_then_tool_loop(request, 12));
    }
}
