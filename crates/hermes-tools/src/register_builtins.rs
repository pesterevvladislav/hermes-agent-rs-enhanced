//! Registers all built-in tool handlers into a ToolRegistry.
//!
//! This is the Rust equivalent of Python's `_discover_tools()` in `model_tools.py`.
//! Each tool handler is instantiated with its default backend and registered
//! in the appropriate toolset.

use std::path::PathBuf;
use std::sync::Arc;

use hermes_config::managed_gateway::{resolve_managed_tool_gateway, ResolveOptions};
use hermes_core::{SkillProvider, TerminalBackend, ToolHandler};

use crate::ToolRegistry;

/// Whether the environment variable has a value.
fn has_env(key: &str) -> bool {
    std::env::var(key).is_ok_and(|value| !value.trim().is_empty())
}

/// Register all built-in tool handlers into the given registry.
///
/// `terminal_backend` is shared by terminal, file read/write handlers.
/// `skill_provider` is shared by the three skills handlers.
///
/// A tool whose backend depends on an environment variable (e.g.
/// `OPENAI_API_KEY`, `FAL_KEY`, `HASS_URL`) is registered only when the
/// variable is there at registration.
pub fn register_builtin_tools(
    registry: &ToolRegistry,
    terminal_backend: Arc<dyn TerminalBackend>,
    skill_provider: Arc<dyn SkillProvider>,
) {
    fn reg(
        registry: &ToolRegistry,
        toolset: &str,
        handler: Arc<dyn ToolHandler>,
        emoji: &str,
        env_deps: Vec<String>,
    ) {
        let schema = handler.schema();
        let name = schema.name.clone();
        let desc = schema.description.clone();
        registry.register(
            name,
            toolset,
            schema,
            handler,
            Arc::new(|| true),
            env_deps,
            true,
            desc,
            emoji,
            None,
        );
    }

    // -- Web tools -----------------------------------------------------------
    reg(
        registry,
        "web",
        Arc::new(crate::tools::web::WebSearchHandler::new(Box::new(
            crate::backends::web::AutoSearchBackend::from_env(),
        ))),
        "🔍",
        vec![],
    );
    reg(
        registry,
        "web",
        Arc::new(crate::tools::web::WebExtractHandler::new(Box::new(
            crate::backends::web::SimpleExtractBackend::new(),
        ))),
        "📄",
        vec![],
    );

    // -- Terminal ------------------------------------------------------------
    // Shared with `process_registry`: a background command of `terminal` is
    // one of its processes.
    let processes = Arc::new(crate::tools::process_registry::ProcessManager::new());
    registry.set_processes(processes.clone());
    reg(
        registry,
        "terminal",
        Arc::new(
            crate::tools::terminal::TerminalHandler::new(terminal_backend.clone())
                .with_processes(processes.clone()),
        ),
        "💻",
        vec![],
    );

    // -- File tools ----------------------------------------------------------
    reg(
        registry,
        "file",
        Arc::new(crate::tools::file::ReadFileHandler::new(
            terminal_backend.clone(),
        )),
        "📖",
        vec![],
    );
    reg(
        registry,
        "file",
        Arc::new(crate::tools::file::WriteFileHandler::new(
            terminal_backend.clone(),
        )),
        "✏️",
        vec![],
    );
    reg(
        registry,
        "file",
        Arc::new(crate::tools::file::PatchHandler::new(Arc::new(
            crate::backends::file::LocalPatchBackend::new(),
        ))),
        "🩹",
        vec![],
    );
    reg(
        registry,
        "file",
        Arc::new(crate::tools::file::SearchFilesHandler::new(Arc::new(
            crate::backends::file::LocalSearchBackend::new(),
        ))),
        "🔎",
        vec![],
    );

    // A tool without its backend is not registered: the model must not see it.

    // -- Vision --------------------------------------------------------------
    if let Ok(backend) = crate::backends::vision::OpenAiVisionBackend::from_env() {
        reg(
            registry,
            "vision",
            Arc::new(crate::tools::vision::VisionAnalyzeHandler::new(Arc::new(
                backend,
            ))),
            "👁️",
            vec!["OPENAI_API_KEY".into()],
        );
    }

    // -- Image generation (fal.ai) -------------------------------------------
    if let Ok(backend) = crate::backends::image_gen::FalImageGenBackend::from_env() {
        reg(
            registry,
            "image_gen",
            Arc::new(crate::tools::image_gen::ImageGenerateHandler::new(
                Arc::new(backend),
            )),
            "🎨",
            vec!["FAL_KEY".into()],
        );
    }

    // -- GPT Image (OpenAI gpt-image-1) -------------------------------------
    if let Ok(backend) = crate::backends::gpt_image::OpenAiGptImageBackend::from_env_or_managed() {
        reg(
            registry,
            "image_gen",
            Arc::new(crate::tools::gpt_image::GptImageHandler::new(Arc::new(
                backend,
            ))),
            "🖼️",
            vec!["OPENAI_API_KEY".into()],
        );
    }

    // -- Video generation (SeedDance2) ---------------------------------------
    if let Ok(backend) = crate::backends::video_gen::SeedDance2Backend::from_env() {
        let backend = Arc::new(backend);
        reg(
            registry,
            "video",
            Arc::new(crate::tools::video_gen::VideoGenerateHandler::new(
                backend.clone(),
            )),
            "🎬",
            vec!["SEEDDANCE_API_KEY".into()],
        );
        reg(
            registry,
            "video",
            Arc::new(crate::tools::video_gen::VideoStatusHandler::new(backend)),
            "📊",
            vec!["SEEDDANCE_API_KEY".into()],
        );
    }

    // -- Audio generation (music, SFX, voice cloning) ------------------------
    if ["SUNO_API_KEY", "FISH_AUDIO_API_KEY", "ELEVENLABS_API_KEY"]
        .iter()
        .any(|key| has_env(key))
    {
        reg(
            registry,
            "audio",
            Arc::new(crate::tools::audio_gen::AudioGenerateHandler::new(
                Arc::new(crate::backends::audio_gen::MultiAudioGenBackend::new()),
            )),
            "🎵",
            vec![],
        );
    }

    // -- Media workflow orchestrator -----------------------------------------
    reg(
        registry,
        "media",
        Arc::new(crate::tools::media_workflow::MediaWorkflowHandler::new(
            Arc::new(crate::tools::media_workflow::PlanningWorkflowBackend::new()),
        )),
        "🎞️",
        vec![],
    );

    // -- Skills (3 tools) ----------------------------------------------------
    reg(
        registry,
        "skills",
        Arc::new(crate::tools::skills::SkillsListHandler::new(
            skill_provider.clone(),
        )),
        "📚",
        vec![],
    );
    reg(
        registry,
        "skills",
        Arc::new(crate::tools::skills::SkillViewHandler::new(
            skill_provider.clone(),
        )),
        "📖",
        vec![],
    );
    reg(
        registry,
        "skills",
        Arc::new(crate::tools::skills::SkillManageHandler::new(
            skill_provider,
        )),
        "⚙️",
        vec![],
    );

    // -- Memory --------------------------------------------------------------
    reg(
        registry,
        "memory",
        Arc::new(crate::tools::memory::MemoryHandler::new(Arc::new(
            crate::backends::memory::FileMemoryBackend::new(),
        ))),
        "🧠",
        vec![],
    );

    // -- Session search ------------------------------------------------------
    {
        let db_path = hermes_data_dir().join("sessions.db");
        if let Ok(backend) = crate::backends::session_search::SqliteSessionSearchBackend::new(
            &db_path.to_string_lossy(),
        ) {
            reg(
                registry,
                "session_search",
                Arc::new(crate::tools::session_search::SessionSearchHandler::new(
                    Arc::new(backend),
                )),
                "🔍",
                vec![],
            );
        } else {
            tracing::warn!("Failed to initialise session search DB; skipping session_search tool");
        }
    }

    // -- Todo ----------------------------------------------------------------
    {
        let todo_path = hermes_data_dir().join("todos.json");
        reg(
            registry,
            "todo",
            Arc::new(
                crate::tools::todo::TodoHandler::new(Arc::new(
                    crate::backends::todo::FileTodoBackend::new(todo_path),
                ))
                .with_events(crate::tools::todo::todo_events()),
            ),
            "📋",
            vec![],
        );
    }

    // -- Clarify -------------------------------------------------------------
    reg(
        registry,
        "clarify",
        Arc::new(crate::tools::clarify::ClarifyHandler::new(Arc::new(
            crate::backends::clarify::SignalClarifyBackend::new(),
        ))),
        "❓",
        vec![],
    );

    // -- Code execution ------------------------------------------------------
    reg(
        registry,
        "code_execution",
        Arc::new(crate::tools::code_execution::ExecuteCodeHandler::new(
            Arc::new(crate::backends::code_execution::LocalCodeExecutionBackend::default()),
        )),
        "🖥️",
        vec![],
    );

    // -- Delegation ----------------------------------------------------------
    reg(
        registry,
        "delegation",
        Arc::new(crate::tools::delegation::DelegateTaskHandler::new(
            Arc::new(crate::backends::delegation::SignalDelegationBackend::new()),
        )),
        "🤝",
        vec![],
    );

    reg(
        registry,
        "delegation",
        Arc::new(crate::tools::delegation::SubagentsHandler),
        "🤝",
        vec![],
    );

    reg(
        registry,
        "delegation",
        Arc::new(crate::tools::urgent_finalization::UrgentFinalizationHandler),
        "🛑",
        vec![],
    );

    // -- Cronjob -------------------------------------------------------------
    reg(
        registry,
        "cronjob",
        Arc::new(crate::tools::cronjob::CronjobHandler::new(Arc::new(
            crate::backends::cronjob::SignalCronjobBackend::new(),
        ))),
        "⏰",
        vec![],
    );

    // -- Messaging -----------------------------------------------------------
    reg(
        registry,
        "messaging",
        Arc::new(crate::tools::messaging::SendMessageHandler::new(Arc::new(
            crate::backends::messaging::SignalMessagingBackend::new(),
        ))),
        "💬",
        vec![],
    );
    reg(
        registry,
        "messaging",
        Arc::new(crate::tools::read_topic::ReadTopicHandler),
        "💬",
        vec![],
    );

    // -- Home Assistant (4 tools) --------------------------------------------
    if let Ok(backend) = crate::backends::homeassistant::HaRestBackend::from_env() {
        let ha_backend: Arc<dyn crate::tools::homeassistant::HomeAssistantBackend> =
            Arc::new(backend);
        let deps = vec!["HASS_URL".into(), "HASS_TOKEN".into()];
        reg(
            registry,
            "homeassistant",
            Arc::new(crate::tools::homeassistant::HaListEntitiesHandler::new(
                ha_backend.clone(),
            )),
            "🏠",
            deps.clone(),
        );
        reg(
            registry,
            "homeassistant",
            Arc::new(crate::tools::homeassistant::HaGetStateHandler::new(
                ha_backend.clone(),
            )),
            "🏠",
            deps.clone(),
        );
        reg(
            registry,
            "homeassistant",
            Arc::new(crate::tools::homeassistant::HaListServicesHandler::new(
                ha_backend.clone(),
            )),
            "🏠",
            deps.clone(),
        );
        reg(
            registry,
            "homeassistant",
            Arc::new(crate::tools::homeassistant::HaCallServiceHandler::new(
                ha_backend,
            )),
            "🏠",
            deps,
        );
    }

    // -- TTS -----------------------------------------------------------------
    reg(
        registry,
        "tts",
        Arc::new(crate::tools::tts::TextToSpeechHandler::new(Arc::new(
            crate::backends::tts::MultiTtsBackend::new(),
        ))),
        "🔊",
        vec![],
    );

    // -- Browser (10 tools) --------------------------------------------------
    {
        let browser_backend: Arc<dyn crate::tools::browser::BrowserBackend> =
            Arc::new(crate::backends::browser::AutoBrowserBackend::from_env());
        reg(
            registry,
            "browser",
            Arc::new(crate::tools::browser::BrowserNavigateHandler::new(
                browser_backend.clone(),
            )),
            "🌐",
            vec![],
        );
        reg(
            registry,
            "browser",
            Arc::new(crate::tools::browser::BrowserSnapshotHandler::new(
                browser_backend.clone(),
            )),
            "📸",
            vec![],
        );
        reg(
            registry,
            "browser",
            Arc::new(crate::tools::browser::BrowserClickHandler::new(
                browser_backend.clone(),
            )),
            "🖱️",
            vec![],
        );
        reg(
            registry,
            "browser",
            Arc::new(crate::tools::browser::BrowserTypeHandler::new(
                browser_backend.clone(),
            )),
            "⌨️",
            vec![],
        );
        reg(
            registry,
            "browser",
            Arc::new(crate::tools::browser::BrowserScrollHandler::new(
                browser_backend.clone(),
            )),
            "📜",
            vec![],
        );
        reg(
            registry,
            "browser",
            Arc::new(crate::tools::browser::BrowserBackHandler::new(
                browser_backend.clone(),
            )),
            "⬅️",
            vec![],
        );
        reg(
            registry,
            "browser",
            Arc::new(crate::tools::browser::BrowserPressHandler::new(
                browser_backend.clone(),
            )),
            "🔘",
            vec![],
        );
        reg(
            registry,
            "browser",
            Arc::new(crate::tools::browser::BrowserGetImagesHandler::new(
                browser_backend.clone(),
            )),
            "🖼️",
            vec![],
        );
        reg(
            registry,
            "browser",
            Arc::new(crate::tools::browser::BrowserVisionHandler::new(
                browser_backend.clone(),
            )),
            "👁️",
            vec![],
        );
        reg(
            registry,
            "browser",
            Arc::new(crate::tools::browser::BrowserConsoleHandler::new(
                browser_backend,
            )),
            "🔧",
            vec![],
        );
    }

    // `mixture_of_agents` has only a stub backend, so it is not registered.

    // -- Process registry ----------------------------------------------------
    reg(
        registry,
        "terminal",
        Arc::new(crate::tools::process_registry::ProcessRegistryHandler::new(
            processes,
        )),
        "📊",
        vec![],
    );

    // -- Transcription -------------------------------------------------------
    let managed = resolve_managed_tool_gateway("openai-audio", ResolveOptions::default());
    if crate::tools::transcription::resolve_transcription_endpoint(managed.as_ref()).is_some() {
        reg(
            registry,
            "voice",
            Arc::new(crate::tools::transcription::TranscriptionHandler),
            "🎙️",
            vec!["OPENAI_API_KEY".into()],
        );
    }

    // -- Voice mode ----------------------------------------------------------
    reg(
        registry,
        "voice",
        Arc::new(crate::tools::voice_mode::VoiceModeHandler::default()),
        "🎤",
        vec![],
    );

    // -- TTS Premium ---------------------------------------------------------
    if has_env("ELEVENLABS_API_KEY") {
        reg(
            registry,
            "tts",
            Arc::new(crate::tools::tts_premium::TtsPremiumHandler::default()),
            "🎵",
            vec!["ELEVENLABS_API_KEY".into()],
        );
    }

    // -- OSV Check -----------------------------------------------------------
    reg(
        registry,
        "security",
        Arc::new(crate::tools::osv_check::OsvCheckHandler),
        "🛡️",
        vec![],
    );

    // -- URL Safety ----------------------------------------------------------
    reg(
        registry,
        "security",
        Arc::new(crate::tools::url_safety::UrlSafetyHandler::default()),
        "🔒",
        vec![],
    );

    // -- Env passthrough -----------------------------------------------------
    crate::tools::env_passthrough::allow_listed(crate::net::config_value(
        "terminal",
        "env_passthrough",
    ));
    reg(
        registry,
        "system",
        Arc::new(crate::tools::env_passthrough::EnvPassthroughHandler),
        "🔧",
        vec![],
    );

    // -- Credential files ----------------------------------------------------
    reg(
        registry,
        "system",
        Arc::new(crate::tools::credential_files::CredentialFilesHandler),
        "🔑",
        vec![],
    );

    // -- Tool result storage -------------------------------------------------
    reg(
        registry,
        "system",
        Arc::new(crate::tools::tool_result_storage::ToolResultStorageHandler::default()),
        "💾",
        vec![],
    );

    tracing::info!("Registered {} built-in tools", registry.list_tools().len());
}

/// Return the Hermes data directory, creating it if needed. Respects
/// `HERMES_HOME` so the TUI and the tool backends read the same files.
fn hermes_data_dir() -> PathBuf {
    let dir = hermes_config::hermes_home();
    let _ = std::fs::create_dir_all(&dir);
    dir
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use hermes_core::{AgentError, CommandOutput, Skill, SkillMeta};

    struct NoTerminal;

    #[async_trait]
    impl TerminalBackend for NoTerminal {
        async fn execute_command(
            &self,
            _: &str,
            _: Option<u64>,
            _: Option<&str>,
            _: bool,
            _: bool,
        ) -> Result<CommandOutput, AgentError> {
            unimplemented!()
        }
        async fn read_file(
            &self,
            _: &str,
            _: Option<u64>,
            _: Option<u64>,
        ) -> Result<String, AgentError> {
            unimplemented!()
        }
        async fn write_file(&self, _: &str, _: &str) -> Result<(), AgentError> {
            unimplemented!()
        }
        async fn file_exists(&self, _: &str) -> Result<bool, AgentError> {
            unimplemented!()
        }
    }

    struct NoSkills;

    #[async_trait]
    impl SkillProvider for NoSkills {
        async fn create_skill(
            &self,
            _: &str,
            _: &str,
            _: Option<&str>,
        ) -> Result<Skill, AgentError> {
            unimplemented!()
        }
        async fn get_skill(&self, _: &str) -> Result<Option<Skill>, AgentError> {
            unimplemented!()
        }
        async fn list_skills(&self) -> Result<Vec<SkillMeta>, AgentError> {
            unimplemented!()
        }
        async fn update_skill(&self, _: &str, _: &str) -> Result<Skill, AgentError> {
            unimplemented!()
        }
        async fn delete_skill(&self, _: &str) -> Result<(), AgentError> {
            unimplemented!()
        }
    }

    #[test]
    fn every_toolset_name_is_a_registered_tool() {
        use crate::toolset::*;

        let _env = hermes_config::managed_gateway::test_lock::lock();
        // Dummy keys so that the tools with a backend are registered too.
        let saved = ["OPENAI_API_KEY", "FAL_KEY", "HASS_URL", "HASS_TOKEN"]
            .map(|key| (key, std::env::var_os(key)));
        for (key, _) in &saved {
            std::env::set_var(key, "http://127.0.0.1:1");
        }
        let registry = ToolRegistry::new();
        register_builtin_tools(&registry, Arc::new(NoTerminal), Arc::new(NoSkills));
        for (key, value) in saved {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        let registered: Vec<String> = registry.list_tools().into_iter().map(|t| t.name).collect();
        let missing: Vec<&str> = [
            TOOLSET_WEB,
            TOOLSET_TERMINAL,
            TOOLSET_FILE,
            TOOLSET_BROWSER,
            TOOLSET_VISION,
            TOOLSET_IMAGE_GEN,
            TOOLSET_SKILLS,
            TOOLSET_MEMORY,
            TOOLSET_SESSION_SEARCH,
            TOOLSET_TODO,
            TOOLSET_CLARIFY,
            TOOLSET_CODE_EXECUTION,
            TOOLSET_DELEGATION,
            TOOLSET_CRONJOB,
            TOOLSET_MESSAGING,
            TOOLSET_HOMEASSISTANT,
        ]
        .concat()
        .into_iter()
        .filter(|name| !registered.iter().any(|r| r == name))
        .collect();
        assert!(missing.is_empty(), "not registered: {missing:?}");
    }

    #[test]
    fn a_tool_without_its_backend_is_not_offered() {
        let _env = hermes_config::managed_gateway::test_lock::lock();
        let saved: Vec<_> = [
            "OPENAI_API_KEY",
            "VOICE_TOOLS_OPENAI_KEY",
            "FAL_KEY",
            "SEEDDANCE_API_KEY",
            "HASS_URL",
            "HASS_TOKEN",
            "ELEVENLABS_API_KEY",
            "SUNO_API_KEY",
            "FISH_AUDIO_API_KEY",
        ]
        .map(|key| (key, std::env::var_os(key)))
        .into();
        saved.iter().for_each(|(key, _)| std::env::remove_var(key));

        let registry = ToolRegistry::new();
        register_builtin_tools(&registry, Arc::new(NoTerminal), Arc::new(NoSkills));
        let offered: Vec<String> = registry
            .get_definitions()
            .into_iter()
            .map(|schema| schema.name)
            .collect();
        for (key, value) in saved {
            if let Some(value) = value {
                std::env::set_var(key, value);
            }
        }

        let broken: Vec<&str> = [
            "mixture_of_agents",
            "vision_analyze",
            "image_generate",
            "gpt_image_generate",
            "video_generate",
            "video_status",
            "audio_generate",
            "transcription",
            "tts_premium",
            "ha_list_entities",
            "ha_get_state",
            "ha_list_services",
            "ha_call_service",
        ]
        .into_iter()
        .filter(|name| offered.iter().any(|o| o == name))
        .collect();
        assert!(broken.is_empty(), "offered without a backend: {broken:?}");
        assert!(offered.iter().any(|name| name == "web_search"));
    }
}
