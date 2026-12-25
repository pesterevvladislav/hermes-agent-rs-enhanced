//! `compression.*`, `memory.*`, `delegation.*` and `auxiliary.*` of config.yaml reach the
//! agent. A separate test binary: the memory limits are process-wide.

use hermes_agent::agent_builder::build_agent_config;
use hermes_config::GatewayConfig;
use hermes_tools::backends::memory::FileMemoryBackend;
use hermes_tools::tools::memory::MemoryBackend;

fn config(yaml: &str) -> GatewayConfig {
    let home = tempfile::tempdir().expect("home");
    std::fs::write(home.path().join("config.yaml"), yaml).expect("config.yaml");
    hermes_config::load_config(home.path().to_str()).expect("load")
}

#[test]
fn a_whitelisted_command_runs_without_a_question() {
    use hermes_tools::approval::{check_approval, configure, ApprovalDecision};
    let dangerous = "rm -rf build";
    configure(&config("model: openai:gpt-4o\n").approval);
    assert!(!matches!(
        check_approval(dangerous),
        ApprovalDecision::Approved
    ));
    configure(&config("approval:\n  whitelist_commands: [\"rm -rf build\"]\n").approval);
    assert!(matches!(
        check_approval(dangerous),
        ApprovalDecision::Approved
    ));
}

#[tokio::test]
async fn config_blocks_reach_the_agent() {
    let built = build_agent_config(
        &config(
            "compression:\n  threshold_tokens: 5000\n\
             memory:\n  nudge_interval: 3\n  memory_char_limit: 10\n  user_profile_enabled: false\n",
        ),
        "openai:gpt-4o",
        Some("cli"),
    );
    assert_eq!(built.compression_threshold_tokens, 5000);
    assert_eq!(built.memory_nudge_interval, 3);

    let dir = tempfile::tempdir().expect("memories");
    let memory = FileMemoryBackend::with_dir(dir.path().to_path_buf());
    let long = memory.add("memory", "longer than ten characters").await;
    assert!(long.is_err(), "memory_char_limit: {long:?}");
    let off = memory.add("user", "short").await;
    assert!(off.is_err(), "user_profile_enabled: {off:?}");

    let picked = build_agent_config(
        &config(
            "delegation:\n  provider: openrouter\n  model: small/model\n  max_iterations: 3\n\
             auxiliary:\n  compression:\n    model: cheap-model\n",
        ),
        "openai:gpt-4o",
        Some("cli"),
    );
    assert_eq!(
        picked.delegation_model.as_deref(),
        Some("openrouter:small/model")
    );
    assert_eq!(picked.delegation.max_iterations, Some(3));
    assert_eq!(picked.compression_model.as_deref(), Some("cheap-model"));

    let ratio_only = build_agent_config(
        &config("compression:\n  threshold: 0.6\n"),
        "openai:gpt-4o",
        Some("cli"),
    );
    assert_eq!(
        ratio_only.compression_threshold_tokens, 0,
        "the default token cap must not hide a configured threshold"
    );
    let off = build_agent_config(
        &config("compression:\n  enabled: false\n"),
        "openai:gpt-4o",
        Some("cli"),
    );
    assert!(!off.compression_enabled, "compression.enabled: false");
}
