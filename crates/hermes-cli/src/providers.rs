/// `--provider NAME` with a model string: the model stays, its provider changes.
/// Only a known name counts as a provider prefix: `llama3:8b` is a model.
pub fn with_provider(provider: &str, model: &str, configured: &[&str]) -> String {
    let bare = match model.split_once(':') {
        Some((prefix, rest))
            if configured.contains(&prefix) || known_providers().contains(&prefix) =>
        {
            rest
        }
        _ => model,
    };
    format!("{provider}:{bare}")
}

pub fn known_providers() -> Vec<&'static str> {
    vec![
        "openai",
        "anthropic",
        "openrouter",
        "deepseek",
        "codex",
        "openai-codex",
        "qwen",
        "kimi",
        "minimax",
        "nous",
        "copilot",
        "copilot-acp",
        "ollama",
    ]
}
