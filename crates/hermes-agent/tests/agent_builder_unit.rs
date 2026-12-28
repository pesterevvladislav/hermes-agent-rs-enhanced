use std::sync::Arc;

use hermes_agent::agent_builder::{
    bridge_tool_registry, build_agent_config, parse_model_string, provider_api_key_from_env,
};
use hermes_config::GatewayConfig;
use hermes_environments::LocalBackend;
use hermes_tools::ToolRegistry;

#[test]
fn python_custom_model_keeps_provider_and_model_separate() {
    assert_eq!(
        parse_model_string("custom:opencode-console:opencode-go/test-model"),
        ("opencode-console", "opencode-go/test-model"),
    );
}

#[test]
fn build_agent_config_copies_core_fields() {
    let mut cfg = GatewayConfig {
        max_turns: 42,
        system_prompt: Some("sys".to_string()),
        personality: Some("coder".to_string()),
        model: Some("openai:gpt-4o-mini".to_string()),
        ..GatewayConfig::default()
    };
    cfg.smart_model_routing.enabled = true;
    cfg.smart_model_routing.max_simple_chars = 123;
    cfg.smart_model_routing.max_simple_words = 17;
    cfg.agent.memory_nudge_interval = 3;
    cfg.agent.skill_creation_nudge_interval = 4;
    cfg.agent.background_review_enabled = false;

    let agent_cfg = build_agent_config(&cfg, "openai:gpt-4o-mini", Some("cli"));
    assert_eq!(agent_cfg.max_turns, 42);
    assert_eq!(agent_cfg.system_prompt.as_deref(), Some("sys"));
    assert_eq!(agent_cfg.personality.as_deref(), Some("coder"));
    assert_eq!(agent_cfg.platform.as_deref(), Some("cli"));
    assert!(agent_cfg.smart_model_routing.enabled);
    assert_eq!(agent_cfg.memory_nudge_interval, 3);
    assert_eq!(agent_cfg.skill_creation_nudge_interval, 4);
    assert!(!agent_cfg.background_review_enabled);
}

#[test]
fn build_agent_config_passes_the_compression_threshold_cap() {
    let model = "openai:gpt-4o-mini";
    let mut cfg = GatewayConfig::default();
    assert_eq!(
        build_agent_config(&cfg, model, None).compression_threshold_tokens,
        100_000
    );

    cfg.session.compression_threshold_tokens = 60_000;
    assert_eq!(
        build_agent_config(&cfg, model, None).compression_threshold_tokens,
        60_000
    );
}

#[test]
fn build_agent_config_takes_the_telegram_home_channel_from_the_platform_block() {
    let model = "openai:gpt-4o-mini";
    let mut cfg = GatewayConfig::default();
    assert_eq!(
        build_agent_config(&cfg, model, None).telegram_home_channel,
        None
    );

    cfg.platforms.insert(
        "telegram".to_string(),
        hermes_config::PlatformConfig {
            home_channel: Some("1234567890".to_string()),
            ..Default::default()
        },
    );
    assert_eq!(
        build_agent_config(&cfg, model, None)
            .telegram_home_channel
            .as_deref(),
        Some("1234567890")
    );
}

#[test]
fn build_agent_config_treats_a_blank_home_channel_as_absent() {
    let model = "openai:gpt-4o-mini";
    for blank in ["", "   ", "\t", "telegram:", "telegram:  "] {
        let mut cfg = GatewayConfig::default();
        cfg.platforms.insert(
            "telegram".to_string(),
            hermes_config::PlatformConfig {
                home_channel: Some(blank.to_string()),
                ..Default::default()
            },
        );
        assert_eq!(
            build_agent_config(&cfg, model, None).telegram_home_channel,
            None,
            "{blank:?}"
        );
    }
    // The value in the agent config is the bare id, whatever the address was written like.
    for written in [" 123 ", "telegram:123", " telegram: 123 "] {
        let mut cfg = GatewayConfig::default();
        cfg.platforms.insert(
            "telegram".to_string(),
            hermes_config::PlatformConfig {
                home_channel: Some(written.to_string()),
                ..Default::default()
            },
        );
        assert_eq!(
            build_agent_config(&cfg, model, None)
                .telegram_home_channel
                .as_deref(),
            Some("123"),
            "{written:?}"
        );
    }
}

/// Without a home chat the only person who may use the bot is the user. Two people, a group
/// or a name give no address: the agent must not guess whose chat it is.
#[test]
fn build_agent_config_takes_the_only_allowed_user_when_no_home_chat_is_set() {
    let chat = |home: Option<&str>, allowed: &[&str]| {
        let mut cfg = GatewayConfig::default();
        cfg.platforms.insert(
            "telegram".to_string(),
            hermes_config::PlatformConfig {
                home_channel: home.map(str::to_string),
                allowed_users: allowed.iter().map(|id| id.to_string()).collect(),
                ..Default::default()
            },
        );
        build_agent_config(&cfg, "openai:gpt-4o-mini", None).telegram_home_channel
    };
    assert_eq!(chat(None, &["123456789"]).as_deref(), Some("123456789"));
    assert_eq!(
        chat(Some(" "), &["123456789"]).as_deref(),
        Some("123456789")
    );
    assert_eq!(chat(Some("77"), &["123456789"]).as_deref(), Some("77"));
    assert_eq!(chat(None, &["123456789", "5"]), None);
    assert_eq!(chat(None, &["-100123"]), None);
    assert_eq!(chat(None, &["*"]), None);
    assert_eq!(chat(None, &[]), None);
}

#[test]
fn provider_api_key_from_env_maps_known_provider() {
    // Non-destructive check: verify mapping exists by setting env at runtime.
    unsafe {
        std::env::set_var("OPENAI_API_KEY", "test-openai-key");
    }
    let key = provider_api_key_from_env("openai");
    assert_eq!(key.as_deref(), Some("test-openai-key"));
}

#[test]
fn bridge_tool_registry_keeps_schema_count() {
    let tools = ToolRegistry::new();
    let terminal_backend: Arc<dyn hermes_core::TerminalBackend> = Arc::new(LocalBackend::default());
    let skill_store = Arc::new(hermes_skills::FileSkillStore::new(
        hermes_skills::FileSkillStore::default_dir(),
    ));
    let skill_provider: Arc<dyn hermes_core::SkillProvider> =
        Arc::new(hermes_skills::SkillManager::new(skill_store));
    hermes_tools::register_builtin_tools(&tools, terminal_backend, skill_provider);

    let defs = tools.get_definitions();
    let bridged = bridge_tool_registry(&tools);
    let bridged_names = bridged.names();
    assert!(
        !defs.is_empty(),
        "builtin tool definitions should be present"
    );
    assert_eq!(
        bridged_names.len(),
        defs.len(),
        "bridged registry count should match source definitions"
    );
}

#[test]
fn build_agent_config_sends_clamped_effort() {
    let cfg = GatewayConfig {
        reasoning_effort: Some("max".to_string()),
        ..GatewayConfig::default()
    };
    let body = |model: &str| build_agent_config(&cfg, model, None).extra_body;
    // Manual-thinking model (4.5): no "max", clamped down. Adaptive 5.x keeps "max".
    assert_eq!(
        body("anthropic:claude-sonnet-4-5").unwrap()["reasoning_effort"],
        "xhigh"
    );
    assert_eq!(
        body("anthropic:claude-opus-5-5").unwrap()["reasoning_effort"],
        "max"
    );
    assert_eq!(body("codex:gpt-5.6").unwrap()["reasoning_effort"], "max");
    assert!(
        build_agent_config(&GatewayConfig::default(), "anthropic:x", None)
            .extra_body
            .is_none()
    );
}
