//! Model metadata, context lengths, and token estimation utilities.
//!
//! Pure utility functions with no agent dependency. Used by context
//! compression and run_agent for pre-flight context checks.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Descending tiers for context length probing when the model is unknown.
pub const CONTEXT_PROBE_TIERS: &[u64] = &[128_000, 64_000, 32_000, 16_000, 8_000];

/// Default context length when no detection method succeeds.
pub const DEFAULT_FALLBACK_CONTEXT: u64 = 128_000;

/// Minimum context length for Hermes Agent tool-calling workflows.
pub const MINIMUM_CONTEXT_LENGTH: u64 = 64_000;

// ---------------------------------------------------------------------------
// ModelMetadataEntry
// ---------------------------------------------------------------------------

/// Metadata about a model from a provider catalog.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelMetadataEntry {
    pub context_length: u64,
    #[serde(default)]
    pub max_completion_tokens: Option<u64>,
    pub name: String,
    #[serde(default)]
    pub pricing: Option<HashMap<String, f64>>,
    #[serde(default)]
    pub supports_vision: bool,
    #[serde(default)]
    pub supports_tools: bool,
    #[serde(default)]
    pub supports_streaming: bool,
}

// ---------------------------------------------------------------------------
// Static default context lengths (thin fallback)
// ---------------------------------------------------------------------------

/// Known model context lengths — family patterns, matched with `contains` on
/// the lower-cased model name, longest key first (a specific key must be
/// strictly longer than its catch-all). Same entries as `DEFAULT_CONTEXT_LENGTHS`
/// of the Python reference (`agent/model_metadata.py`), keys lower-cased.
/// Provider-specific resolution should use live APIs first.
static DEFAULT_CONTEXT_LENGTHS: &[(&str, u64)] = &[
    // Anthropic: bare ids only. Haiku 4.5 and older fall to the catch-all.
    ("claude-fable-5", 1_000_000),
    ("claude-fable", 1_000_000),
    ("claude-mythos", 1_000_000),
    ("claude-opus-5", 1_000_000),
    ("claude-sonnet-5", 1_000_000),
    ("claude-haiku-5", 1_000_000),
    ("claude-opus-4-8", 1_000_000),
    ("claude-opus-4.8", 1_000_000),
    ("claude-opus-4-7", 1_000_000),
    ("claude-opus-4.7", 1_000_000),
    ("claude-opus-4-6", 1_000_000),
    ("claude-sonnet-4-6", 1_000_000),
    ("claude-opus-4.6", 1_000_000),
    ("claude-sonnet-4.6", 1_000_000),
    ("claude", 200_000),
    // OpenAI direct API. 5.4-nano/-mini are 400k, not 1.05M; the Codex spark
    // model is listed so that "gpt-5" (400k) does not win.
    ("gpt-6.3-astra", 1_050_000),
    ("gpt-6.2-astra", 1_050_000),
    ("gpt-6.2-sol", 1_050_000),
    ("gpt-6-astra", 1_050_000),
    ("gpt-6.1-sol", 1_050_000),
    ("gpt-6.1-terra", 1_050_000),
    ("gpt-6-sol", 1_050_000),
    ("gpt-6-luna", 1_050_000),
    ("gpt-5.6", 1_050_000),
    ("gpt-5.6-luna", 1_050_000),
    ("gpt-5.6-terra", 1_050_000),
    ("gpt-5.6-sol", 1_050_000),
    ("gpt-5.5", 1_050_000),
    ("gpt-5.4-nano", 400_000),
    ("gpt-5.4-mini", 400_000),
    ("gpt-5.4", 1_050_000),
    ("gpt-5.3-codex-spark", 128_000),
    ("gpt-5.1-chat", 128_000),
    ("gpt-5", 400_000),
    ("gpt-4.1", 1_047_576),
    ("gpt-4", 128_000),
    // Google
    ("gemini", 1_048_576),
    ("gemma-4", 256_000),
    ("gemma4", 256_000),
    ("gemma-4-31b", 256_000),
    ("gemma-3", 131_072),
    ("gemma", 8_192),
    // DeepSeek: the V4 family and the chat/reasoner aliases are 1M.
    ("deepseek-v4-pro", 1_000_000),
    ("deepseek-v4.1-flash", 1_000_000),
    ("deepseek-v4-flash", 1_000_000),
    ("deepseek-chat", 1_000_000),
    ("deepseek-reasoner", 1_000_000),
    ("deepseek-flash", 1_000_000),
    ("deepseek", 128_000),
    // Meta, Muse Spark, Thinking Machines
    ("llama", 131_072),
    ("muse-spark-1.3", 1_048_576),
    ("muse-spark", 1_048_576),
    ("inkling", 1_048_576),
    // Qwen
    ("qwen3.8-max", 1_000_000),
    ("qwen3.8-flash", 1_000_000),
    ("qwen3.6-plus", 1_048_576),
    ("qwen3.7-plus", 1_048_576),
    ("qwen3-coder-plus", 1_000_000),
    ("qwen3-coder", 262_144),
    ("qwen3-max", 262_144),
    ("qwen", 131_072),
    // MiniMax
    ("minimax-m4", 1_000_000),
    ("minimax-m3", 1_000_000),
    ("minimax", 204_800),
    // GLM
    ("glm-5.3", 1_048_576),
    ("glm-5.3-flash", 1_048_576),
    ("glm-5.3:batch", 1_048_576),
    ("glm-5.3:us", 1_048_576),
    ("glm-5.3-flash:batch", 1_048_576),
    ("glm-5.3-flash:us", 1_048_576),
    ("glm-5.3-flashx", 1_048_576),
    ("glm-5.2", 1_048_576),
    ("glm-5.2:free", 256_000),
    ("glm-5.1", 204_800),
    ("glm-5-turbo", 202_752),
    ("glm-5v-turbo", 202_752),
    ("glm-5", 204_800),
    ("glm-4.7-flash", 202_752),
    ("glm-4.7", 204_800),
    ("glm-4.6v", 131_072),
    ("glm-4.6", 204_800),
    ("glm", 202_752),
    // xAI Grok
    ("grok-composer", 200_000),
    ("grok-build-latest", 500_000),
    ("grok-build", 256_000),
    ("grok-code-fast", 256_000),
    ("grok-2-vision", 8_192),
    ("grok-4-1-fast", 2_000_000),
    ("grok-4-fast", 2_000_000),
    ("grok-4.20", 1_000_000),
    ("grok-4.7", 500_000),
    ("grok-4.6", 500_000),
    ("grok-4.5", 500_000),
    ("grok-4.3", 1_000_000),
    ("grok-4", 256_000),
    ("grok-3", 131_072),
    ("grok-2", 131_072),
    ("grok", 131_072),
    // Kimi
    ("kimi-k3", 1_048_576),
    ("kimi", 262_144),
    // Upstage Solar
    ("solar-open2", 262_144),
    ("solar-pro3", 131_072),
    ("solar-pro2", 65_536),
    ("solar-mini", 32_768),
    ("solar-", 524_288),
    // Tencent Hunyuan, Amazon Ergo
    ("hy4-preview", 1_048_576),
    ("hy3-preview", 262_144),
    ("hy3", 262_144),
    ("ergo-1", 1_048_576),
    // Stealth models, NVIDIA Nemotron, Poolside Laguna, Arcee, OpenRouter
    ("x-preview-f", 1_048_576),
    ("ox-alpha", 1_048_576),
    ("union-alpha", 262_144),
    ("nemotron-3.5-lightning", 1_000_000),
    ("nemotron-3.5-super-vl", 1_000_000),
    ("nemotron", 131_072),
    ("laguna-s-2.1", 262_144),
    ("laguna-xs-2.1", 262_144),
    ("trinity", 262_144),
    ("elephant", 262_144),
    // Hugging Face Inference Providers (org/name ids)
    ("qwen/qwen3.5-397b-a17b", 131_072),
    ("qwen/qwen3.5-35b-a3b", 131_072),
    ("deepseek-ai/deepseek-v3.2", 65_536),
    ("moonshotai/kimi-k2.5", 262_144),
    ("moonshotai/kimi-k2.6", 262_144),
    ("moonshotai/kimi-k2-thinking", 262_144),
    ("minimaxai/minimax-m2.5", 204_800),
    ("xiaomimimo/mimo-v2-flash", 262_144),
    ("mimo-v2.6-pro-ultraspeed", 1_048_576),
    ("mimo-v2.6-pro", 1_048_576),
    ("mimo-v2.6-flash", 1_048_576),
    ("mimo-v2-pro", 1_048_576),
    ("mimo-v2.5-pro", 1_048_576),
    ("mimo-v2.5", 1_048_576),
    ("mimo-v2-omni", 262_144),
    ("mimo-v2-flash", 262_144),
    ("zai-org/glm-5", 202_752),
];

// ---------------------------------------------------------------------------
// Model info (enriched)
// ---------------------------------------------------------------------------

/// Comprehensive model information including capabilities and pricing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelInfo {
    pub name: String,
    pub provider: String,
    pub context_window: u64,
    pub max_output_tokens: Option<u64>,
    pub supports_vision: bool,
    pub supports_tools: bool,
    pub supports_streaming: bool,
    pub supports_reasoning: bool,
    pub input_cost_per_million: Option<f64>,
    pub output_cost_per_million: Option<f64>,
}

/// Static database of well-known models.
pub fn known_models() -> Vec<ModelInfo> {
    vec![
        ModelInfo {
            name: "gpt-4o".into(),
            provider: "openai".into(),
            context_window: 128_000,
            max_output_tokens: Some(16_384),
            supports_vision: true,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: true,
            input_cost_per_million: Some(2.50),
            output_cost_per_million: Some(10.00),
        },
        ModelInfo {
            name: "gpt-4o-mini".into(),
            provider: "openai".into(),
            context_window: 128_000,
            max_output_tokens: Some(16_384),
            supports_vision: true,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: false,
            input_cost_per_million: Some(0.15),
            output_cost_per_million: Some(0.60),
        },
        ModelInfo {
            name: "gpt-4.1".into(),
            provider: "openai".into(),
            context_window: 1_047_576,
            max_output_tokens: Some(32_768),
            supports_vision: true,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: true,
            input_cost_per_million: Some(2.00),
            output_cost_per_million: Some(8.00),
        },
        ModelInfo {
            name: "gpt-4.1-mini".into(),
            provider: "openai".into(),
            context_window: 1_047_576,
            max_output_tokens: Some(32_768),
            supports_vision: true,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: false,
            input_cost_per_million: Some(0.40),
            output_cost_per_million: Some(1.60),
        },
        ModelInfo {
            name: "gpt-4.1-nano".into(),
            provider: "openai".into(),
            context_window: 1_047_576,
            max_output_tokens: Some(32_768),
            supports_vision: true,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: false,
            input_cost_per_million: Some(0.10),
            output_cost_per_million: Some(0.40),
        },
        ModelInfo {
            name: "o3".into(),
            provider: "openai".into(),
            context_window: 200_000,
            max_output_tokens: Some(100_000),
            supports_vision: false,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: true,
            input_cost_per_million: Some(10.00),
            output_cost_per_million: Some(40.00),
        },
        ModelInfo {
            name: "o3-mini".into(),
            provider: "openai".into(),
            context_window: 200_000,
            max_output_tokens: Some(100_000),
            supports_vision: false,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: true,
            input_cost_per_million: Some(1.10),
            output_cost_per_million: Some(4.40),
        },
        ModelInfo {
            name: "claude-opus-4-6".into(),
            provider: "anthropic".into(),
            context_window: 1_000_000,
            max_output_tokens: Some(128_000),
            supports_vision: true,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: true,
            input_cost_per_million: Some(15.00),
            output_cost_per_million: Some(75.00),
        },
        ModelInfo {
            name: "claude-sonnet-4-6".into(),
            provider: "anthropic".into(),
            context_window: 1_000_000,
            max_output_tokens: Some(64_000),
            supports_vision: true,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: true,
            input_cost_per_million: Some(3.00),
            output_cost_per_million: Some(15.00),
        },
        ModelInfo {
            name: "claude-sonnet-4".into(),
            provider: "anthropic".into(),
            context_window: 200_000,
            max_output_tokens: Some(64_000),
            supports_vision: true,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: true,
            input_cost_per_million: Some(3.00),
            output_cost_per_million: Some(15.00),
        },
        ModelInfo {
            name: "claude-3-5-haiku".into(),
            provider: "anthropic".into(),
            context_window: 200_000,
            max_output_tokens: Some(8_192),
            supports_vision: true,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: false,
            input_cost_per_million: Some(0.80),
            output_cost_per_million: Some(4.00),
        },
        ModelInfo {
            name: "gemini-2.5-pro".into(),
            provider: "google".into(),
            context_window: 1_048_576,
            max_output_tokens: Some(65_536),
            supports_vision: true,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: true,
            input_cost_per_million: Some(1.25),
            output_cost_per_million: Some(10.00),
        },
        ModelInfo {
            name: "gemini-2.5-flash".into(),
            provider: "google".into(),
            context_window: 1_048_576,
            max_output_tokens: Some(65_536),
            supports_vision: true,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: true,
            input_cost_per_million: Some(0.15),
            output_cost_per_million: Some(0.60),
        },
        ModelInfo {
            name: "gemini-2.0-flash".into(),
            provider: "google".into(),
            context_window: 1_048_576,
            max_output_tokens: Some(8_192),
            supports_vision: true,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: false,
            input_cost_per_million: Some(0.10),
            output_cost_per_million: Some(0.40),
        },
        ModelInfo {
            name: "deepseek-chat".into(),
            provider: "deepseek".into(),
            context_window: 1_000_000,
            max_output_tokens: Some(8_192),
            supports_vision: false,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: false,
            input_cost_per_million: Some(0.14),
            output_cost_per_million: Some(0.28),
        },
        ModelInfo {
            name: "deepseek-reasoner".into(),
            provider: "deepseek".into(),
            context_window: 1_000_000,
            max_output_tokens: Some(8_192),
            supports_vision: false,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: true,
            input_cost_per_million: Some(0.55),
            output_cost_per_million: Some(2.19),
        },
        ModelInfo {
            name: "deepseek-v4-flash".into(),
            provider: "deepseek".into(),
            context_window: 1_000_000,
            max_output_tokens: Some(384_000),
            supports_vision: false,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: true,
            input_cost_per_million: Some(0.14),
            output_cost_per_million: Some(0.28),
        },
        ModelInfo {
            name: "deepseek-v4-pro".into(),
            provider: "deepseek".into(),
            context_window: 1_000_000,
            max_output_tokens: Some(384_000),
            supports_vision: false,
            supports_tools: true,
            supports_streaming: true,
            supports_reasoning: true,
            input_cost_per_million: Some(1.74),
            output_cost_per_million: Some(3.48),
        },
    ]
}

// ---------------------------------------------------------------------------
// Lookup functions
// ---------------------------------------------------------------------------

/// Look up model info by name (substring match, longest wins).
pub fn get_model_info(model_name: &str) -> Option<ModelInfo> {
    let lower = model_name.to_lowercase();
    let models = known_models();
    let mut best: Option<&ModelInfo> = None;
    let mut best_len = 0;

    for info in &models {
        let key = info.name.to_lowercase();
        if lower.contains(&key) && key.len() > best_len {
            best = Some(info);
            best_len = key.len();
        }
    }

    best.cloned()
}

/// Check if a model supports vision.
pub fn supports_vision(model: &str) -> bool {
    get_model_info(model)
        .map(|m| m.supports_vision)
        .unwrap_or(false)
}

/// Check if a model supports tool/function calling.
pub fn supports_tools(model: &str) -> bool {
    get_model_info(model)
        .map(|m| m.supports_tools)
        .unwrap_or(true)
}

/// Get the maximum output tokens for a model.
pub fn max_output_tokens(model: &str) -> Option<u64> {
    get_model_info(model).and_then(|m| m.max_output_tokens)
}

/// Get the context window for a model using the hardcoded fallback table.
/// The longest matching key wins over the known models and the defaults together;
/// at equal length the known model wins.
pub fn get_model_context_length(model: &str) -> u64 {
    let model_lower = model.to_lowercase();

    let known = get_model_info(model);
    // Hardcoded defaults (fuzzy match, longest key; the first one at equal length)
    let default = DEFAULT_CONTEXT_LENGTHS
        .iter()
        .filter(|(key, _)| model_lower.contains(key))
        .fold(None::<&(&str, u64)>, |best, entry| match best {
            Some(b) if b.0.len() >= entry.0.len() => Some(b),
            _ => Some(entry),
        });

    match (known, default) {
        (Some(info), Some((key, _))) if info.name.len() >= key.len() => info.context_window,
        (_, Some((_, length))) => *length,
        (Some(info), None) => info.context_window,
        (None, None) => DEFAULT_FALLBACK_CONTEXT,
    }
}

/// Get the next lower probe tier for context length probing.
pub fn get_next_probe_tier(current: u64) -> Option<u64> {
    CONTEXT_PROBE_TIERS
        .iter()
        .copied()
        .find(|&tier| tier < current)
}

// ---------------------------------------------------------------------------
// Token estimation
// ---------------------------------------------------------------------------

/// Rough token estimate (~4 chars/token) for pre-flight checks.
/// Uses ceiling division so short texts never estimate as 0.
pub fn estimate_tokens_rough(text: &str) -> u64 {
    if text.is_empty() {
        return 0;
    }
    (text.len() as u64).div_ceil(4)
}

/// Rough token estimate for a serialized message list.
pub fn estimate_messages_tokens_rough(messages: &[serde_json::Value]) -> u64 {
    let total_chars: usize = messages.iter().map(|m| m.to_string().len()).sum();
    (total_chars as u64).div_ceil(4)
}

/// Rough token estimate for a full request (messages + system + tools).
pub fn estimate_request_tokens_rough(
    messages: &[serde_json::Value],
    system_prompt: &str,
    tools: Option<&[serde_json::Value]>,
) -> u64 {
    let mut total_chars = system_prompt.len();
    total_chars += messages.iter().map(|m| m.to_string().len()).sum::<usize>();
    if let Some(tools) = tools {
        total_chars += tools.iter().map(|t| t.to_string().len()).sum::<usize>();
    }
    (total_chars as u64).div_ceil(4)
}

// ---------------------------------------------------------------------------
// Error parsing
// ---------------------------------------------------------------------------

/// Try to extract the actual context limit from an API error message.
pub fn parse_context_limit_from_error(error_msg: &str) -> Option<u64> {
    let lower = error_msg.to_lowercase();
    let patterns = &[
        r"(?:max(?:imum)?|limit)\s*(?:context\s*)?(?:length|size|window)?\s*(?:is|of|:)?\s*(\d{4,})",
        r"context\s*(?:length|size|window)\s*(?:is|of|:)?\s*(\d{4,})",
        r"(\d{4,})\s*(?:token)?\s*(?:context|limit)",
    ];

    for pattern in patterns {
        if let Ok(re) = regex::Regex::new(pattern) {
            if let Some(caps) = re.captures(&lower) {
                if let Some(m) = caps.get(1) {
                    if let Ok(limit) = m.as_str().parse::<u64>() {
                        if (1024..=10_000_000).contains(&limit) {
                            return Some(limit);
                        }
                    }
                }
            }
        }
    }
    None
}

/// Detect "max_tokens too large" errors and return available output tokens.
pub fn parse_available_output_tokens_from_error(error_msg: &str) -> Option<u64> {
    let lower = error_msg.to_lowercase();
    if !lower.contains("max_tokens") || !lower.contains("available") {
        return None;
    }

    let patterns = &[
        r"available_tokens[:\s]+(\d+)",
        r"available\s+tokens[:\s]+(\d+)",
        r"=\s*(\d+)\s*$",
    ];

    for pattern in patterns {
        if let Ok(re) = regex::Regex::new(pattern) {
            if let Some(caps) = re.captures(&lower) {
                if let Some(m) = caps.get(1) {
                    if let Ok(tokens) = m.as_str().parse::<u64>() {
                        if tokens >= 1 {
                            return Some(tokens);
                        }
                    }
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Provider inference
// ---------------------------------------------------------------------------

/// Infer the provider name from a base URL.
pub fn infer_provider_from_url(base_url: &str) -> Option<&'static str> {
    let lower = base_url.to_lowercase();
    let mappings: &[(&str, &str)] = &[
        ("api.openai.com", "openai"),
        ("chatgpt.com", "openai"),
        ("api.anthropic.com", "anthropic"),
        ("api.z.ai", "zai"),
        ("api.moonshot.ai", "kimi-coding"),
        ("api.minimax", "minimax"),
        ("dashscope.aliyuncs.com", "alibaba"),
        ("openrouter.ai", "openrouter"),
        ("generativelanguage.googleapis.com", "gemini"),
        ("api.deepseek.com", "deepseek"),
        ("api.githubcopilot.com", "copilot"),
        ("api.x.ai", "xai"),
    ];

    for (pattern, provider) in mappings {
        if lower.contains(pattern) {
            return Some(provider);
        }
    }
    None
}

/// Check if a base URL points to a local machine.
pub fn is_local_endpoint(base_url: &str) -> bool {
    let lower = base_url.to_lowercase();
    lower.contains("localhost")
        || lower.contains("127.0.0.1")
        || lower.contains("::1")
        || lower.contains("0.0.0.0")
        || lower.contains(".docker.internal")
        || lower.contains(".containers.internal")
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_get_model_context_length() {
        assert_eq!(get_model_context_length("gpt-4o"), 128_000);
        assert_eq!(get_model_context_length("claude-opus-4-6"), 1_000_000);
        assert_eq!(get_model_context_length("gemini-2.0-flash"), 1_048_576);
        assert_eq!(
            get_model_context_length("unknown-model"),
            DEFAULT_FALLBACK_CONTEXT
        );
    }

    #[test]
    fn the_longest_key_wins_over_known_models_and_defaults_together() {
        // `o3` of the known models matches in the middle of the word `solar-pro3`.
        assert_eq!(get_model_context_length("solar-pro3"), 131_072);
        assert_eq!(get_model_context_length("upstage/solar-pro3"), 131_072);
        assert_eq!(get_model_context_length("o3"), 200_000);
        assert_eq!(get_model_context_length("openai/o3"), 200_000);
        // Equal length: the known model wins, as before.
        assert_eq!(get_model_context_length("claude-opus-4-6"), 1_000_000);
    }

    #[test]
    fn claude_five_and_late_four_models_have_a_one_million_window() {
        for model in [
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "claude-opus-4-8",
            "claude-opus-4.7",
            "claude-haiku-5",
            "anthropic/claude-opus-5-5",
        ] {
            assert_eq!(get_model_context_length(model), 1_000_000, "{model}");
        }
    }

    #[test]
    fn older_haiku_keeps_the_two_hundred_thousand_window() {
        for model in ["claude-haiku-4-5", "claude-3-5-haiku"] {
            assert_eq!(get_model_context_length(model), 200_000, "{model}");
        }
    }

    #[test]
    fn gpt_five_family_windows_follow_the_longest_key() {
        assert_eq!(get_model_context_length("gpt-5.6-sol"), 1_050_000);
        assert_eq!(get_model_context_length("gpt-5.4-mini"), 400_000);
        assert_eq!(get_model_context_length("gpt-5"), 400_000);
    }

    #[test]
    fn deepseek_aliases_of_the_v4_family_have_a_one_million_window() {
        assert_eq!(get_model_context_length("deepseek-chat"), 1_000_000);
        assert_eq!(get_model_context_length("deepseek-reasoner"), 1_000_000);
        assert_eq!(get_model_context_length("deepseek-coder"), 128_000);
    }

    #[test]
    fn test_estimate_tokens_rough() {
        assert_eq!(estimate_tokens_rough(""), 0);
        assert_eq!(estimate_tokens_rough("hello world"), 3); // 11 chars -> 3
        assert_eq!(estimate_tokens_rough("hi"), 1); // 2 chars -> ceiling(5/4) = 1
    }

    #[test]
    fn test_get_model_info() {
        let info = get_model_info("gpt-4o").unwrap();
        assert_eq!(info.context_window, 128_000);
        assert!(info.supports_vision);
    }

    #[test]
    fn test_supports_vision() {
        assert!(supports_vision("gpt-4o"));
        assert!(supports_vision("claude-opus-4-6"));
        assert!(!supports_vision("deepseek-chat"));
    }

    #[test]
    fn test_get_next_probe_tier() {
        assert_eq!(get_next_probe_tier(128_000), Some(64_000));
        assert_eq!(get_next_probe_tier(64_000), Some(32_000));
        assert_eq!(get_next_probe_tier(8_000), None);
    }

    #[test]
    fn test_infer_provider() {
        assert_eq!(
            infer_provider_from_url("https://api.openai.com/v1"),
            Some("openai")
        );
        assert_eq!(
            infer_provider_from_url("https://api.anthropic.com"),
            Some("anthropic")
        );
        assert_eq!(infer_provider_from_url("http://localhost:8080"), None);
    }

    #[test]
    fn test_is_local_endpoint() {
        assert!(is_local_endpoint("http://localhost:8080"));
        assert!(is_local_endpoint("http://127.0.0.1:11434"));
        assert!(!is_local_endpoint("https://api.openai.com"));
    }
}
