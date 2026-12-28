//! Reasoning effort vocabulary per provider and model.
//!
//! Port of the Anthropic, Codex, OpenRouter and OpenCode parts of
//! `agent/reasoning_effort.py` in the Python project. Other providers answer
//! `None`, which the UI shows as "unavailable".

/// Weakest to strongest.
pub const EFFORT_LADDER: [&str; 8] = [
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];

const ANTHROPIC_ADAPTIVE: &[&str] = &["low", "medium", "high", "xhigh", "max"];
const ANTHROPIC_ADAPTIVE_NO_XHIGH: &[&str] = &["low", "medium", "high", "max"];
const ANTHROPIC_MANUAL: &[&str] = &["low", "medium", "high", "xhigh"];

// Port of `_LEGACY_MANUAL_THINKING_CLAUDE_SUBSTRINGS` and `_NO_XHIGH_CLAUDE_SUBSTRINGS`
// in `agent/anthropic_adapter.py`.
const LEGACY_MANUAL: &[&str] = &[
    "claude-3",
    "claude-opus-4-0",
    "claude-opus-4.0",
    "claude-opus-4-1",
    "claude-opus-4.1",
    "claude-sonnet-4-0",
    "claude-sonnet-4.0",
    "claude-opus-4-2025",
    "claude-sonnet-4-2025",
    "claude-opus-4-5",
    "claude-opus-4.5",
    "claude-sonnet-4-5",
    "claude-sonnet-4.5",
    "claude-haiku-4-5",
    "claude-haiku-4.5",
];
const NO_XHIGH: &[&str] = &[
    "claude-opus-4-6",
    "claude-opus-4.6",
    "claude-sonnet-4-6",
    "claude-sonnet-4.6",
];

fn matches_any(model: &str, list: &[&str]) -> bool {
    let model = model.to_lowercase();
    list.iter().any(|s| model.contains(s))
}

/// Claude 4.6+ uses adaptive thinking; unknown Claude models default to it.
pub fn anthropic_is_adaptive(model: &str) -> bool {
    model.to_lowercase().contains("claude") && !matches_any(model, LEGACY_MANUAL)
}

/// Claude 4.7+ answers 400 to `temperature`, `top_p` and `top_k`; unknown Claude models count as new.
pub fn anthropic_forbids_sampling(model: &str) -> bool {
    anthropic_is_adaptive(model) && !matches_any(model, NO_XHIGH)
}

// Port of `_ANTHROPIC_OUTPUT_LIMITS` in `agent/anthropic_adapter.py`. A model that is not here
// gets `DEFAULT_OUTPUT_LIMIT`.
const DEFAULT_OUTPUT_LIMIT: u32 = 128_000;
const OUTPUT_LIMITS: &[(&str, u32)] = &[
    ("claude-opus-4-8", 128_000),
    ("claude-opus-4-7", 128_000),
    ("claude-opus-4-6", 128_000),
    ("claude-opus-4-5", 64_000),
    ("claude-opus-4", 32_000),
    ("claude-sonnet-4-6", 64_000),
    ("claude-sonnet-4-5", 64_000),
    ("claude-sonnet-4", 64_000),
    ("claude-haiku-4-5", 64_000),
    ("claude-3-7-sonnet", 128_000),
    ("claude-3-5-sonnet", 8_192),
    ("claude-3-5-haiku", 8_192),
    ("claude-3-opus", 4_096),
    ("claude-3-sonnet", 4_096),
    ("claude-3-haiku", 4_096),
    ("minimax", 131_072),
    ("qwen3", 65_536),
];

/// `max_tokens` when the caller gives none. Thoughts count toward it, so a small value leaves no
/// room for the answer. The longest matching name wins.
pub fn anthropic_output_limit(model: &str) -> u32 {
    let model = model.to_lowercase().replace('.', "-");
    OUTPUT_LIMITS
        .iter()
        .filter(|(name, _)| model.contains(name))
        .max_by_key(|(name, _)| name.len())
        .map_or(DEFAULT_OUTPUT_LIMIT, |(_, limit)| *limit)
}

/// Haiku before 5.5 gets no thinking request.
pub fn anthropic_is_pre_thinking_haiku(model: &str) -> bool {
    let m = model.to_lowercase();
    m.contains("haiku") && !(m.contains("haiku-5-5") || m.contains("haiku-5.5"))
}

/// `output_config.effort` for an adaptive model: `xhigh` falls back to `max` on 4.6.
pub fn anthropic_adaptive_effort(model: &str, effort: &str) -> &'static str {
    match effort {
        "ultra" | "max" => "max",
        "xhigh" if matches_any(model, NO_XHIGH) => "max",
        "xhigh" => "xhigh",
        "high" => "high",
        "low" | "minimal" => "low",
        _ => "medium",
    }
}

/// `budget_tokens` of manual thinking.
pub fn anthropic_budget(effort: &str) -> u64 {
    match effort {
        "xhigh" | "max" | "ultra" => 32000,
        "high" => 16000,
        "low" | "minimal" => 4000,
        _ => 8000,
    }
}

fn anthropic_efforts(model: &str) -> Option<&'static [&'static str]> {
    if anthropic_is_pre_thinking_haiku(model) {
        None
    } else if !anthropic_is_adaptive(model) {
        Some(ANTHROPIC_MANUAL)
    } else if matches_any(model, NO_XHIGH) {
        Some(ANTHROPIC_ADAPTIVE_NO_XHIGH)
    } else {
        Some(ANTHROPIC_ADAPTIVE)
    }
}
const CODEX_GPT56: &[&str] = &["none", "low", "medium", "high", "xhigh", "max"];
const CODEX_LEGACY: &[&str] = &["none", "low", "medium", "high", "xhigh"];
const CODEX_ASTRA: &[&str] = &["low", "medium", "high", "xhigh", "max"];
const OLLAMA_EFFORTS: &[&str] = &["none", "low", "medium", "high"];
const COMPAT_EFFORTS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];
const GLM52_EFFORTS: &[&str] = &["high", "max"];
const OX_ALPHA_EFFORTS: &[&str] = &["low", "high", "max"];

/// Levels the model accepts, or `None` when the route has no effort control.
pub fn supported_efforts(provider: &str, model: &str) -> Option<&'static [&'static str]> {
    let bare = model.trim().to_lowercase();
    let bare = bare.rsplit('/').next().unwrap_or_default();
    match provider {
        "anthropic" => anthropic_efforts(bare),
        // `think` levels of the native route; `none` switches thinking off.
        "ollama" => Some(OLLAMA_EFFORTS),
        "codex" | "openai-codex" => Some(
            if matches!(
                bare.trim_end_matches("-900k"),
                "gpt-6-astra" | "gpt-6.2-astra" | "gpt-6.2-sol"
            ) || bare.starts_with("gpt-6.1-sol")
            {
                CODEX_ASTRA
            } else if bare.contains("gpt-5.6")
                || bare.starts_with("gpt-6-sol")
                || bare.starts_with("gpt-6-luna")
                || bare.starts_with("gpt-daybreak-blue-latest")
            {
                CODEX_GPT56
            } else {
                CODEX_LEGACY
            },
        ),
        // The catalog of a model can list fewer levels; the request then fails with a
        // visible error of the server.
        "openrouter" if anthropic_is_adaptive(bare) => anthropic_efforts(bare),
        "openrouter" => Some(COMPAT_EFFORTS),
        // Only models with a plain `reasoning_effort` field; the others need a
        // `thinking` object that this program does not send.
        "opencode" | "opencode-zen" | "opencode-go" | "opencode-console" => {
            if ["glm-5.2", "glm-5-2", "glm-5p2"]
                .iter()
                .any(|name| bare.contains(name))
            {
                Some(GLM52_EFFORTS)
            } else if bare == "x-preview-f-free" {
                Some(OX_ALPHA_EFFORTS)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Keep a supported level; else the nearest weaker one, else the weakest.
/// Unknown levels and unknown vocabularies pass through unchanged.
pub fn clamp_effort(effort: &str, supported: &[&str]) -> String {
    let requested = effort.trim().to_lowercase();
    let rank = |level: &str| EFFORT_LADDER.iter().position(|l| *l == level);
    let Some(wanted) = rank(&requested) else {
        return effort.to_string();
    };
    if supported.is_empty() || supported.contains(&requested.as_str()) {
        return effort.to_string();
    }
    // "none" disables thinking: never a clamp target for an enabled request.
    let candidates: Vec<_> = supported
        .iter()
        .filter(|l| **l != "none" && rank(l).is_some())
        .collect();
    let below = candidates
        .iter()
        .filter(|l| rank(l).unwrap() < wanted)
        .max_by_key(|l| rank(l));
    let pick = below.or_else(|| candidates.iter().min_by_key(|l| rank(l)));
    pick.map_or_else(|| effort.to_string(), |l| (**l).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openrouter_and_opencode_offer_the_levels_of_the_python_project() {
        let compat: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];
        let openrouter = |model| supported_efforts("openrouter", model);
        assert_eq!(openrouter("openai/gpt-5.5"), Some(compat));
        assert_eq!(
            openrouter("anthropic/claude-sonnet-4.6"),
            Some(ANTHROPIC_ADAPTIVE_NO_XHIGH)
        );
        for provider in [
            "opencode",
            "opencode-zen",
            "opencode-go",
            "opencode-console",
        ] {
            let levels = |model| supported_efforts(provider, model);
            assert_eq!(levels("glm-5.2"), Some(&["high", "max"][..]), "{provider}");
            assert_eq!(
                levels("x-preview-f-free"),
                Some(&["low", "high", "max"][..])
            );
            assert_eq!(levels("qwen3-coder"), None);
        }
    }

    #[test]
    fn vocabulary_follows_provider_and_model() {
        assert_eq!(
            supported_efforts("anthropic", "claude-opus-5-5"),
            Some(ANTHROPIC_ADAPTIVE)
        );
        assert_eq!(
            supported_efforts("anthropic", "claude-opus-4-6"),
            Some(ANTHROPIC_ADAPTIVE_NO_XHIGH)
        );
        assert_eq!(
            supported_efforts("anthropic", "claude-sonnet-4-5"),
            Some(ANTHROPIC_MANUAL)
        );
        assert_eq!(supported_efforts("anthropic", "claude-haiku-4-5"), None);
        assert_eq!(supported_efforts("codex", "gpt-5.5"), Some(CODEX_LEGACY));
        assert_eq!(
            supported_efforts("codex", "openai/gpt-5.6"),
            Some(CODEX_GPT56)
        );
        assert_eq!(
            supported_efforts("codex", "gpt-6-astra-900k"),
            Some(CODEX_ASTRA)
        );
        assert_eq!(supported_efforts("deepseek", "x/y"), None);
        assert_eq!(
            supported_efforts("ollama", "qwen:latest"),
            Some(OLLAMA_EFFORTS)
        );
    }

    #[test]
    fn ollama_levels_clamp_to_none_low_medium_high() {
        assert_eq!(clamp_effort("xhigh", OLLAMA_EFFORTS), "high");
        assert_eq!(clamp_effort("max", OLLAMA_EFFORTS), "high");
        assert_eq!(clamp_effort("minimal", OLLAMA_EFFORTS), "low");
        assert_eq!(clamp_effort("none", OLLAMA_EFFORTS), "none");
    }

    #[test]
    fn clamp_never_escalates_or_disables() {
        assert_eq!(clamp_effort("high", ANTHROPIC_MANUAL), "high");
        assert_eq!(clamp_effort("max", ANTHROPIC_MANUAL), "xhigh");
        assert_eq!(clamp_effort("minimal", CODEX_LEGACY), "low");
        assert_eq!(clamp_effort("none", CODEX_ASTRA), "low");
        assert_eq!(clamp_effort("weird", ANTHROPIC_MANUAL), "weird");
    }
}
