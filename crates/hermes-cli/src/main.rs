#![allow(
    clippy::type_complexity,
    clippy::print_literal,
    clippy::field_reassign_with_default,
    clippy::useless_format,
    clippy::needless_borrow,
    clippy::unwrap_or_default,
    unused_variables
)]
//! Hermes Agent — binary entry point.
//!
//! Initializes logging, parses CLI arguments, and dispatches to the
//! appropriate subcommand handler.

use clap::CommandFactory;
use clap::Parser;
use clap_complete::{generate, Shell as CompletionShell};
use hermes_cli::app::provider_api_key_from_env;
use hermes_cli::cli::{Cli, CliCommand};
use hermes_cli::gateway_restart::{gateway_pid_is_alive, read_gateway_pid, remove_pid_file};
#[cfg(unix)]
use hermes_cli::gateway_restart::{wait_idle, WAIT_WARNING};
use hermes_cli::tui::TuiMode;
use hermes_cli::App;
use hermes_config::{
    apply_user_config_patch, gateway_pid_path_in, hermes_home, load_config, load_user_config_file,
    platform_token_or_extra, save_config_yaml, state_dir, user_config_field_display,
    validate_config, ConfigError, PlatformConfig,
};
use hermes_core::AgentError;
#[cfg(test)]
use hermes_core::PlatformAdapter;
use hermes_cron::{cron_scheduler_for_data_dir, CronError};
#[cfg(test)]
use hermes_gateway::Gateway;
use hermes_telemetry::init_telemetry_from_env_to;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::Arc;

use hermes_agent::auth::{self, FileTokenStore, OAuthCredential};
#[tokio::main]
async fn main() {
    hermes_core::secret_env::hide_process_memory();
    hermes_cli::restart::remember_start();
    let mut cli = Cli::parse_from(Cli::normalize_args(std::env::args_os()));
    if matches!(cli.effective_command(), CliCommand::Send { .. })
        && (std::env::var_os(hermes_core::session_topic::SESSION_CHAT_ENV).is_some()
            || std::env::var_os(hermes_core::session_topic::SESSION_TOPIC_ENV).is_some())
    {
        eprintln!("Agents must use send_message");
        std::process::exit(1);
    }
    // First: every later path (config, logs, sessions, skills) follows the home.
    if let Some(name) = &cli.profile {
        if let Err(e) = hermes_cli::profiles::use_profile(name) {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    }

    // The flags restore a chat in the TUI; other commands would drop them silently.
    // The bot continues a closed chat with `chat --from-topic`.
    let restores = matches!(
        cli.effective_command(),
        CliCommand::Hermes
            | CliCommand::Chat {
                from_topic: true,
                ..
            }
    );
    if cli.resume_spec().is_some() && !restores {
        eprintln!("Error: --resume and --continue only apply to the interactive chat");
        std::process::exit(1);
    }

    init_tracing(&cli);
    // Refusals are recorded in the Hermes home folder.
    hermes_skills::record_refusals_in(hermes_config::hermes_home().join("failed-guards"));
    if command_runs_agent(&cli.effective_command()) {
        let home = hermes_config::hermes_home();
        let profile = home
            .strip_prefix(hermes_config::root_home(&home).join("profiles"))
            .ok()
            .and_then(|p| p.to_str())
            .unwrap_or("default");
        tracing::info!(
            executable = ?std::env::current_exe(),
            version = env!("CARGO_PKG_VERSION"),
            profile,
            "hermes started"
        );
    }
    // The proxy of the configuration applies to every client made after this.
    // A broken configuration is reported by the command itself.
    if let Some(proxy) = load_config(cli.config_dir.as_deref())
        .ok()
        .and_then(|config| config.proxy)
    {
        hermes_tools::net::export_proxy_env(&proxy);
    }
    // After the configuration: loading it reads the `.env` of the home.
    hermes_skills::record_refusals_in(refusal_record_dir(
        std::env::var_os("HERMES_REFUSAL_DIR"),
        &hermes_home(),
    ));
    install_builtin_skills(&cli);

    tracing::debug!("Hermes Agent starting");

    // Held until the command ends, so that its drop runs before any exit.
    let worktree = match enter_worktree(&mut cli) {
        Ok(worktree) => worktree,
        Err(e) => {
            eprintln!("Error: --worktree: {e}");
            std::process::exit(1);
        }
    };

    let mut restart = None;
    let result = match cli.effective_command() {
        CliCommand::Hermes => run_interactive(cli).await.map(|request| restart = request),
        CliCommand::Chat {
            query,
            preload_skill,
            yolo,
            from_topic,
        } => {
            hermes_cli::commands::handle_cli_chat(&cli, query, preload_skill, yolo, from_topic)
                .await
        }
        CliCommand::Model {
            provider_model,
            sub_action,
            sub_arg,
        } => {
            // "hermes model provider list" → delegate to runtime-provider handler
            if provider_model.as_deref() == Some("provider") {
                hermes_cli::commands::handle_cli_runtime_provider(
                    sub_action,
                    sub_arg,
                    cli.config_dir.as_deref(),
                )
                .await
            } else {
                run_model(cli, provider_model).await
            }
        }
        CliCommand::Tools { action, name } => run_tools(cli, action, name).await,
        CliCommand::Config { action, key, value } => {
            // "hermes config set region <value>" → delegate to region handler
            if action.as_deref() == Some("set") && key.as_deref() == Some("region") {
                hermes_cli::commands::handle_cli_region(Some("set".to_string()), value).await
            } else {
                run_config(cli, action, key, value).await
            }
        }
        CliCommand::Gateway {
            action,
            platform,
            detach,
            binary,
            deploy,
        } => {
            if detach || deploy {
                run_gateway_replace(cli, action, binary, deploy).await
            } else if binary.is_some() {
                Err(AgentError::Config(
                    "--binary goes with `gateway restart --detach`".into(),
                ))
            // "hermes gateway setup whatsapp" → delegate to whatsapp handler
            } else if let (Some("setup"), Some(plat)) = (action.as_deref(), platform.as_deref()) {
                match plat {
                    "whatsapp" | "wa" => {
                        hermes_cli::commands::handle_cli_whatsapp(Some("setup".to_string())).await
                    }
                    _ => run_gateway(cli, action).await,
                }
            } else {
                run_gateway(cli, action).await
            }
        }
        CliCommand::Setup => run_setup().await,
        CliCommand::Doctor => run_doctor(cli).await,
        CliCommand::Update => run_update().await,
        CliCommand::Status => run_status(cli).await,
        CliCommand::Logs { lines, follow } => run_logs(cli, lines, follow).await,
        CliCommand::Profile { action, name } => run_profile(cli, action, name).await,
        CliCommand::Auth {
            action,
            provider,
            qr,
            model,
        } => {
            // "hermes auth login lumio" → delegate to lumio handler
            if action.as_deref() == Some("login") && provider.as_deref() == Some("lumio") {
                run_lumio(Some("login".to_string()), model).await
            } else {
                run_auth(cli, action, provider, qr).await
            }
        }
        CliCommand::Skills {
            action,
            name,
            extra,
        } => hermes_cli::commands::handle_cli_skills(action, name, extra).await,
        CliCommand::Plugins {
            action,
            name,
            git_ref,
            allow_untrusted_git_host,
        } => {
            hermes_cli::commands::handle_cli_plugins(
                action,
                name,
                git_ref,
                allow_untrusted_git_host,
            )
            .await
        }
        CliCommand::Memory { action, provider } => {
            // "hermes memory setup redis" → delegate to memory-setup handler
            if action.as_deref() == Some("setup") || provider.is_some() {
                hermes_cli::commands::handle_cli_memory_setup(action, provider).await
            } else {
                hermes_cli::commands::handle_cli_memory(action).await
            }
        }
        CliCommand::Mcp { action, server } => {
            hermes_cli::commands::handle_cli_mcp(action, server).await
        }
        CliCommand::Sessions {
            action,
            id,
            name,
            output,
        } => {
            // "hermes sessions dump" → delegate to dump
            if action.as_deref() == Some("dump") {
                run_dump(cli, id, output).await
            } else if action.as_deref() == Some("stats") {
                hermes_cli::commands::handle_cli_insights(30, None).await
            } else {
                hermes_cli::commands::handle_cli_sessions(action, id, name).await
            }
        }
        CliCommand::Acp { action } => hermes_cli::commands::handle_cli_acp(&cli, action).await,
        CliCommand::Backup { output, secrets } => {
            hermes_cli::commands::handle_cli_backup(output, secrets).await
        }
        CliCommand::Import { path } => hermes_cli::commands::handle_cli_import(path).await,
        CliCommand::Version => hermes_cli::commands::handle_cli_version(),
        CliCommand::Cron {
            action,
            id,
            schedule,
            prompt,
        } => run_cron(cli, action, id, schedule, prompt).await,
        CliCommand::Serve {
            action,
            host,
            port,
            no_gateway,
            no_cron,
        } => run_serve(cli, action, host, port, no_gateway, no_cron).await,
        CliCommand::Cloud {
            action,
            agent_id,
            prompt,
            env,
            attempts,
            email,
            password,
            url_override,
            register,
            once,
            poll_interval_secs,
            limit,
            json,
        } => {
            run_cloud(
                action,
                agent_id,
                prompt,
                env,
                attempts,
                email,
                password,
                url_override,
                register,
                once,
                poll_interval_secs,
                limit,
                json,
            )
            .await
        }
        CliCommand::Completion { shell } => run_completion(shell),
        CliCommand::Uninstall { yes } => run_uninstall(yes).await,
        CliCommand::Send {
            to,
            new_topic: Some(name),
            quiet: _,
            text,
        } => run_send_to_new_topic(cli.config_dir.as_deref(), &to, &name, text).await,
        CliCommand::Send {
            to,
            new_topic: None,
            quiet,
            text,
        } => run_send(cli.config_dir.as_deref(), &to, quiet, text).await,
    };
    if let Some(request) = restart.filter(|_| result.is_ok()) {
        // The new process works in the folder of the worktree: it must stay.
        std::mem::forget(worktree);
        exec_restart(request);
    }
    drop(worktree);

    if let Err(e) = result {
        eprintln!("Error: {}", e);
        std::process::exit(1);
    }
}

/// Replace this process with the new one of `/restart`. `exec` returns only on failure.
fn exec_restart(request: hermes_cli::restart::Request) -> ! {
    use std::os::unix::process::CommandExt;
    let mut command = std::process::Command::new(&request.binary);
    command.args(&request.args).env_clear();
    if let Some(start) = hermes_cli::restart::start() {
        command.envs(start.env.iter().map(|(k, v)| (k, v)));
    }
    let error = command.exec();
    eprintln!("Error: cannot restart: {error}");
    let resume = request
        .args
        .iter()
        .find(|arg| arg.to_string_lossy().starts_with("--resume="))
        .map(|arg| arg.to_string_lossy().into_owned());
    if let Some(resume) = resume {
        eprintln!("Go on with the chat: hermes-rs {resume}");
    }
    std::process::exit(1);
}

/// Initialize the tracing subscriber with env filter.
///
/// Commands that draw on the terminal or speak a protocol on stdout log to
/// `<home>/logs/hermes.log` (read by `hermes logs`): stdout lines would be
/// drawn over the TUI or corrupt the protocol stream. `send` joins them so that
/// `send -q` prints nothing on success.
fn init_tracing(cli: &Cli) {
    let default = if cli.verbose { "debug" } else { "info" };
    let log_file = matches!(
        cli.effective_command(),
        CliCommand::Hermes
            | CliCommand::Chat { .. }
            | CliCommand::Setup
            | CliCommand::Model { .. }
            | CliCommand::Acp { .. }
            | CliCommand::Send { .. }
    )
    .then(|| log_file_path(cli));
    init_telemetry_from_env_to("hermes-cli", default, log_file, log_limit(cli));
}

/// Whether a command runs an agent and so needs the built-in skill. Bare `gateway`
/// and `gateway start` run one; `gateway status`, `stop` and `setup` do not. `serve`
/// follows the same rule: only bare `serve` and `serve start` run an agent.
fn command_runs_agent(command: &CliCommand) -> bool {
    match command {
        CliCommand::Hermes | CliCommand::Chat { .. } => true,
        CliCommand::Gateway { action, .. } | CliCommand::Serve { action, .. } => {
            matches!(action.as_deref(), None | Some("start" | "restart"))
        }
        CliCommand::Acp { action } => action.as_deref() == Some("start"),
        _ => false,
    }
}

/// Where a refusal of the skill guard is written: `HERMES_REFUSAL_DIR` when it holds a
/// full path, else `failed-guards` in the home.
fn refusal_record_dir(set: Option<std::ffi::OsString>, home: &Path) -> PathBuf {
    if let Some(dir) = set.map(PathBuf::from) {
        if dir.is_absolute() {
            return dir;
        }
        tracing::warn!(
            "HERMES_REFUSAL_DIR is not a full path, it is ignored: {}",
            dir.display()
        );
    }
    home.join("failed-guards")
}

/// Whether `home` is a home of the Python Hermes. The Python Hermes creates
/// `state.db` in its home and in each profile home; hermes-rs never creates a file
/// of that name (it uses `sessions.db`). The file is looked for in `home` itself and,
/// when the parent folder of `home` is named `profiles`, in the parent of `profiles`,
/// so a new profile folder of a Python home without `state.db` yet counts too. Other
/// ancestors are not looked at: a `state.db` of another program higher up must not turn
/// the skill off. The path itself is not compared with `~/.hermes`: the default home of
/// this binary is `~/.hermes` as well, and a fresh install there must get the skill.
fn is_python_hermes_home(home: &Path) -> bool {
    let profiles_parent = home
        .parent()
        .filter(|parent| parent.file_name().is_some_and(|name| name == "profiles"))
        .and_then(Path::parent);
    std::iter::once(home)
        .chain(profiles_parent)
        .any(|dir| dir.join("state.db").is_file())
}

/// Write the built-in skills into `<home>/skills/` for the commands that run an
/// agent. A failure only warns: the agent works without the skill. A Python Hermes
/// home is left alone: a profile launcher may inherit `HERMES_HOME=~/.hermes`,
/// and the Python agent would read there that it is hermes-rs.
fn install_builtin_skills(cli: &Cli) {
    if !command_runs_agent(&cli.effective_command()) {
        return;
    }
    let home = hermes_home();
    if is_python_hermes_home(&home) {
        return;
    }
    match hermes_agent::skill_orchestrator::ensure_builtin_skills(&home) {
        Ok(true) => tracing::info!(
            "built-in skill hermes-agent written under {}",
            home.display()
        ),
        Ok(false) => {}
        Err(e) => tracing::warn!(
            "cannot write the built-in skill under {}: {e}",
            home.display()
        ),
    }
}

/// `hermes-rs send --to telegram:CHAT_ID[:THREAD_ID] [-q] [TEXT]`.
///
/// The target is checked before stdin is read, so a wrong platform fails at once.
/// An error goes to `main`, which prints it and exits with code 1.
async fn run_send(
    config_dir: Option<&str>,
    to: &str,
    quiet: bool,
    text: Option<String>,
) -> Result<(), AgentError> {
    use hermes_core::session_topic::{send_address, SESSION_TOPIC_ENV};

    let asked = hermes_cli::live_messaging::parse_send_target(to)?;
    // Set when an agent of a chat runs this command.
    let topic = std::env::var(SESSION_TOPIC_ENV).ok();
    let address = send_address(&asked, topic.as_deref()).map_err(AgentError::Config)?;
    if address != asked {
        eprintln!(
            "telegram:{asked} is a chat root: sent to the topic of the session, telegram:{address}"
        );
    }
    let to = &format!("telegram:{address}");
    let mut text = hermes_cli::live_messaging::resolve_send_text(text, &mut std::io::stdin())?;
    let config = load_config(config_dir).map_err(|e| AgentError::Config(e.to_string()))?;
    let adapter = hermes_cli::live_messaging::telegram_adapter_for_send(&config)?;
    let agent = hermes_cli::live_messaging::SendingAgent::from_env();
    if let Some(agent) = &agent {
        text = agent.mark(&text);
    }
    let ids = hermes_cli::live_messaging::send_telegram_text(&adapter, to, &text).await?;
    if !quiet {
        println!("Sent {} message(s) to {to}", ids.len());
    }
    if let Some(agent) = agent {
        agent.save(to, ids, text);
    }
    Ok(())
}

/// `hermes-rs send --to telegram:CHAT_ID --new-topic NAME [-q] [TEXT]`.
///
/// The text is read before the topic is created, so a call without a text leaves no empty
/// topic. The address goes to stdout also with `-q`: the caller cannot learn it another way.
async fn run_send_to_new_topic(
    config_dir: Option<&str>,
    to: &str,
    name: &str,
    text: Option<String>,
) -> Result<(), AgentError> {
    use hermes_cli::live_messaging as live;

    let session_topic = std::env::var(hermes_core::session_topic::SESSION_TOPIC_ENV).ok();
    let chat_id = live::new_topic_chat(to, session_topic.as_deref())?;
    let mut text = live::resolve_send_text(text, &mut std::io::stdin())?;
    let config = load_config(config_dir).map_err(|e| AgentError::Config(e.to_string()))?;
    let adapter = live::telegram_adapter_for_send(&config)?;
    let agent = live::SendingAgent::from_env();
    let mut _one_topic = None;
    if let Some(agent) = &agent {
        _one_topic = agent.one_new_topic()?;
        text = agent.mark(&text);
    }
    let (address, ids) = live::send_to_new_topic(&adapter, &chat_id, name, &text).await?;
    println!("{address}");
    if let Some(agent) = agent {
        agent.save(&address, ids, text);
    }
    Ok(())
}

fn log_file_path(cli: &Cli) -> std::path::PathBuf {
    cli.config_dir
        .as_deref()
        .map(std::path::PathBuf::from)
        .unwrap_or_else(hermes_config::hermes_home)
        .join("logs")
        .join("hermes.log")
}

/// The `logging:` keys of `config.yaml`. A config that does not load gives the
/// default limit: the command that needs the config reports the error itself.
fn log_limit(cli: &Cli) -> hermes_telemetry::LogLimit {
    load_config(cli.config_dir.as_deref())
        .map(|config| hermes_cli::gateway_restart::log_limit_of(&config))
        .unwrap_or_default()
}

/// `-w`: only for a chat; `-C` stays valid after the change of folder.
fn enter_worktree(cli: &mut Cli) -> Result<Option<hermes_cli::worktree::Worktree>, String> {
    let chat = matches!(
        cli.effective_command(),
        CliCommand::Hermes | CliCommand::Chat { .. }
    );
    if !cli.worktree || !chat {
        return Ok(None);
    }
    if let Some(dir) = &cli.config_dir {
        let full = std::path::absolute(dir).map_err(|e| e.to_string())?;
        cli.config_dir = Some(full.to_string_lossy().into_owned());
    }
    hermes_cli::worktree::Worktree::enter().map(Some)
}

/// Run the interactive REPL (default command).
async fn run_interactive(cli: Cli) -> Result<Option<hermes_cli::restart::Request>, AgentError> {
    let env_mode = native_mode_from_env();
    let mode = if cli.native {
        TuiMode::Native
    } else if cli.fullscreen && env_mode != TuiMode::Native {
        TuiMode::Fullscreen
    } else {
        env_mode
    };
    let resume = cli.resume_spec();
    let mut app = App::new(cli).await?;
    if let Some(spec) = resume {
        // Before the TUI draws: a missing session is an error, never an empty chat.
        hermes_cli::commands::resume_at_start(&mut app, &spec)?;
        if let Some(saved) =
            hermes_cli::restart::take(&hermes_config::hermes_home(), &app.session_id)
        {
            hermes_cli::restart::restore(&mut app, saved);
        }
    }
    hermes_cli::gateway_restart::autostart_gateway(&app.config);
    hermes_cli::tui::run_mode(app, mode).await
}

fn env_truthy(value: Option<&str>) -> bool {
    matches!(
        value.unwrap_or("").trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn env_falsy(value: Option<&str>) -> bool {
    matches!(
        value.unwrap_or("").trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

fn termux_tui_mode() -> bool {
    let is_termux = std::env::var("TERMUX_VERSION").is_ok_and(|v| !v.is_empty())
        || std::env::var("PREFIX").is_ok_and(|p| p.contains("/data/data/com.termux/files/usr"));
    termux_mode(
        is_termux,
        std::env::var("HERMES_TUI_TERMUX_MODE").ok().as_deref(),
    )
}

fn termux_mode(is_termux: bool, override_value: Option<&str>) -> bool {
    if !is_termux {
        return false;
    }
    match override_value.map(str::trim) {
        None | Some("") => true,
        Some(value) => env_truthy(Some(value)),
    }
}

/// `HERMES_TUI_NATIVE` forces native scrollback; otherwise `HERMES_TUI_INLINE`
/// picks it, defaulting to inline on Termux. Mirrors
/// `ui-tui/src/config/env.ts:26-77` and `lib/termux.ts`.
fn native_mode_from_env() -> TuiMode {
    native_mode(
        std::env::var("HERMES_TUI_NATIVE").ok().as_deref(),
        std::env::var("HERMES_TUI_INLINE").ok().as_deref(),
        termux_tui_mode(),
    )
}

fn native_mode(native: Option<&str>, inline: Option<&str>, termux: bool) -> TuiMode {
    // Termux no longer changes the default: inline is the default everywhere.
    let _ = termux;
    if env_truthy(native) {
        TuiMode::Native
    } else if env_falsy(inline) {
        TuiMode::Fullscreen
    } else {
        TuiMode::Inline
    }
}

/// Handle `hermes model [provider:model]`.
async fn run_model(cli: Cli, provider_model: Option<String>) -> Result<(), AgentError> {
    let config =
        load_config(cli.config_dir.as_deref()).map_err(|e| AgentError::Config(e.to_string()))?;

    match provider_model {
        Some(pm) => {
            hermes_cli::model_catalog::validate(&config, &pm)?;
            hermes_agent::agent_builder::validate_provider(&config, &pm)?;
            println!("Model available: {}", pm);
            println!("(To persist, run: hermes config set model {})", pm);
        }
        None => {
            let current = config.model.as_deref().unwrap_or("gpt-4o");
            println!("Current model: {}", current);

            println!("\nAvailable models:");
            for model in hermes_cli::model_catalog::models(&config, current).await {
                println!("  {}", model.label);
            }
            println!("\nUsage: hermes-rs --model <provider>:<model>");
        }
    }
    Ok(())
}

/// Handle `hermes tools [list | enable <name> | disable <name>]`. The choice is
/// `tools_config.disabled` of config.yaml.
async fn run_tools(
    cli: Cli,
    action: Option<String>,
    name: Option<String>,
) -> Result<(), AgentError> {
    let config =
        load_config(cli.config_dir.as_deref()).map_err(|e| AgentError::Config(e.to_string()))?;
    let registry = std::sync::Arc::new(hermes_tools::ToolRegistry::new());
    let skills = std::sync::Arc::new(hermes_skills::FileSkillStore::new(
        hermes_skills::FileSkillStore::dir_in(config.home_dir.as_deref()),
    ));
    hermes_tools::register_builtin_tools(
        &registry,
        std::sync::Arc::new(hermes_environments::LocalBackend::default()),
        std::sync::Arc::new(hermes_skills::SkillManager::new(skills)),
    );
    hermes_cron::register_cronjob_tool(&registry, &hermes_cli::app::config_home(&config));
    let mut tools: Vec<(String, String)> = registry
        .list_tools()
        .into_iter()
        .map(|tool| (tool.toolset, tool.name))
        .collect();
    tools.sort();

    let disable = match action.as_deref() {
        None | Some("list") => {
            let off = &config.tools_config.disabled;
            for (toolset, tool) in &tools {
                let mark = if off.contains(toolset) || off.contains(tool) {
                    "off"
                } else {
                    "on "
                };
                println!("  {mark}  {toolset:<18} {tool}");
            }
            for server in &config.mcp_servers {
                let mark = if off.contains(&server.name) {
                    "off"
                } else {
                    "on "
                };
                println!("  {mark}  {:<18} (MCP server)", server.name);
            }
            println!("\nhermes tools disable <tool or toolset>, hermes tools enable <name>");
            return Ok(());
        }
        Some("disable") => true,
        Some("enable") => false,
        Some(other) => {
            return Err(AgentError::Config(format!(
                "unknown tools action '{other}': use list, enable or disable"
            )));
        }
    };
    let name = name.ok_or_else(|| {
        AgentError::Config("name a tool or a toolset of `hermes tools list`".to_string())
    })?;
    let known = tools
        .iter()
        .any(|(toolset, tool)| *toolset == name || *tool == name)
        || config.mcp_servers.iter().any(|server| server.name == name)
        || name.starts_with("mcp_");
    if disable && !known {
        return Err(AgentError::Config(format!(
            "unknown tool or toolset '{name}': see `hermes tools list`"
        )));
    }

    let path = hermes_state_root(&cli).join("config.yaml");
    let mut disk = load_user_config_file(&path).map_err(|e| AgentError::Config(e.to_string()))?;
    disk.tools_config.disabled.retain(|off| *off != name);
    if disable {
        disk.tools_config.disabled.push(name.clone());
    }
    save_config_yaml(&path, &disk).map_err(|e| AgentError::Config(e.to_string()))?;
    println!(
        "{name} is {} -> {}",
        if disable { "off" } else { "on" },
        path.display()
    );
    Ok(())
}

/// Handle `hermes config [action] [key] [value]`.
async fn run_config(
    cli: Cli,
    action: Option<String>,
    key: Option<String>,
    value: Option<String>,
) -> Result<(), AgentError> {
    let config =
        load_config(cli.config_dir.as_deref()).map_err(|e| AgentError::Config(e.to_string()))?;

    match action.as_deref() {
        None => {
            // Show full config as JSON
            let json = serde_json::to_string_pretty(&config)
                .map_err(|e| AgentError::Config(e.to_string()))?;
            println!("{}", json);
        }
        Some("get") => {
            let key = key.ok_or_else(|| {
                AgentError::Config("Missing key. Usage: hermes config get <key>".into())
            })?;
            match user_config_field_display(&config, &key) {
                Ok(s) => println!("{}", s),
                Err(ConfigError::NotFound(_)) => println!("Unknown config key: {}", key),
                Err(e) => return Err(AgentError::Config(e.to_string())),
            }
        }
        Some("set") => {
            let key = key.ok_or_else(|| {
                AgentError::Config("Missing key. Usage: hermes config set <key> <value>".into())
            })?;
            let value = value.ok_or_else(|| {
                AgentError::Config("Missing value. Usage: hermes config set <key> <value>".into())
            })?;
            let base: PathBuf = cli
                .config_dir
                .as_ref()
                .map(PathBuf::from)
                .unwrap_or_else(hermes_home);
            let cfg_path = base.join("config.yaml");
            let mut disk =
                load_user_config_file(&cfg_path).map_err(|e| AgentError::Config(e.to_string()))?;
            apply_user_config_patch(&mut disk, &key, &value)
                .map_err(|e| AgentError::Config(e.to_string()))?;
            validate_config(&disk).map_err(|e| AgentError::Config(e.to_string()))?;
            save_config_yaml(&cfg_path, &disk).map_err(|e| AgentError::Config(e.to_string()))?;
            println!("Saved {} = {} -> {}", key, value, cfg_path.display());
        }
        Some("show") => {
            let json = serde_json::to_string_pretty(&config)
                .map_err(|e| AgentError::Config(e.to_string()))?;
            println!("{}", json);
        }
        Some("path") => {
            let base: PathBuf = cli
                .config_dir
                .as_ref()
                .map(PathBuf::from)
                .unwrap_or_else(hermes_home);
            let cfg_path = base.join("config.yaml");
            println!("{}", cfg_path.display());
        }
        Some("env-path") => {
            let env_path = hermes_home().join(".env");
            println!("{}", env_path.display());
            if env_path.exists() {
                println!("(exists)");
            } else {
                println!("(not found — create it to set environment overrides)");
            }
        }
        Some("check") | Some("validate") => {
            println!("Validating configuration...");
            match validate_config(&config) {
                Ok(()) => println!("Configuration is valid. ✓"),
                Err(e) => println!("Configuration error: {}", e),
            }
        }
        Some("edit") => {
            let base: PathBuf = cli
                .config_dir
                .as_ref()
                .map(PathBuf::from)
                .unwrap_or_else(hermes_home);
            let cfg_path = base.join("config.yaml");
            let editor = std::env::var("EDITOR").unwrap_or_else(|_| "vi".into());
            println!("Opening {} with {}...", cfg_path.display(), editor);
            let status = std::process::Command::new(&editor).arg(&cfg_path).status();
            match status {
                Ok(s) if s.success() => println!("Config saved."),
                Ok(s) => println!("Editor exited with: {}", s),
                Err(e) => println!("Could not launch editor '{}': {}", editor, e),
            }
        }
        Some("migrate") => {
            println!("Config Migration");
            println!("----------------");
            let base: PathBuf = cli
                .config_dir
                .as_ref()
                .map(PathBuf::from)
                .unwrap_or_else(hermes_home);
            let old_json = base.join("config.json");
            let new_yaml = base.join("config.yaml");
            if old_json.exists() && !new_yaml.exists() {
                println!("Found legacy config.json — converting to config.yaml...");
                match std::fs::read_to_string(&old_json) {
                    Ok(content) => {
                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&content) {
                            match serde_yaml::to_string(&val) {
                                Ok(yaml) => {
                                    hermes_config::write_secret_file(&new_yaml, &yaml)
                                        .map_err(|e| AgentError::Io(e.to_string()))?;
                                    println!("Migrated config.json -> config.yaml");
                                    println!("The old config.json was preserved.");
                                }
                                Err(e) => println!("YAML conversion error: {}", e),
                            }
                        } else {
                            println!("Could not parse config.json as JSON.");
                        }
                    }
                    Err(e) => println!("Could not read config.json: {}", e),
                }
            } else if new_yaml.exists() {
                println!("config.yaml already exists. No migration needed.");
            } else {
                println!("No legacy config.json found. Nothing to migrate.");
            }
        }
        Some(other) => {
            println!("Unknown config action: '{}'.", other);
            println!("Available: show, get, set, path, env-path, check, edit, migrate");
        }
    }
    Ok(())
}

/// Config/state root shared by CLI, `hermes gateway`, cron, and `webhooks.json`.
fn hermes_state_root(cli: &Cli) -> PathBuf {
    state_dir(cli.config_dir.as_deref().map(Path::new))
}

fn gateway_pid_path_for_cli(cli: &Cli) -> PathBuf {
    gateway_pid_path_in(hermes_state_root(cli))
}

fn serve_pid_path_for_cli(cli: &Cli) -> PathBuf {
    hermes_state_root(cli).join("serve.pid")
}

#[cfg(unix)]
fn gateway_pid_terminate(pid: u32) -> std::io::Result<()> {
    let r = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    if r == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(unix))]
fn gateway_pid_terminate(_pid: u32) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "gateway stop is not supported on this platform",
    ))
}

/// The config `hermes gateway` runs with: the loaded config, with `-m MODEL` over its model
/// (the same override `chat` applies).
fn load_gateway_config(cli: &Cli) -> Result<hermes_config::GatewayConfig, AgentError> {
    let mut config =
        load_config(cli.config_dir.as_deref()).map_err(|e| AgentError::Config(e.to_string()))?;
    if cli.model.is_some() {
        config.model = cli.model.clone();
    }
    Ok(config)
}

/// `gateway restart --detach` starts the deployer and returns; with `deploy` this process is the
/// deployer (see `hermes_cli::gateway_restart`).
#[cfg(unix)]
async fn run_gateway_replace(
    cli: Cli,
    action: Option<String>,
    binary: Option<PathBuf>,
    deploy: bool,
) -> Result<(), AgentError> {
    use hermes_cli::gateway_restart::{replace_gateway, request_restart, Replaced, VERIFY_TIMEOUT};

    if action.as_deref() != Some("restart") {
        return Err(AgentError::Config(
            "--detach goes with `gateway restart`".into(),
        ));
    }
    // Checked while the old gateway still runs. Absolute: the new one starts in another folder.
    let binary = match binary {
        Some(path) => std::fs::canonicalize(&path)
            .map_err(|e| AgentError::Io(format!("--binary {}: {e}", path.display())))?,
        None => {
            std::env::current_exe().map_err(|e| AgentError::Io(format!("find this binary: {e}")))?
        }
    };
    let home = hermes_state_root(&cli);
    let pid_path = gateway_pid_path_for_cli(&cli);
    if !deploy {
        let Some(gateway) = read_gateway_pid(&pid_path).filter(|pid| gateway_pid_is_alive(*pid))
        else {
            return Err(AgentError::Io(
                "no gateway runs: use `gateway start`".into(),
            ));
        };
        let deployer = request_restart(&pid_path, &home, gateway)
            .map_err(|e| AgentError::Io(format!("start the deployer: {e}")))?;
        let deployer = match deployer {
            Some(pid) => format!("deployer PID {pid}"),
            None => format!("gateway PID {gateway} starts the deployer"),
        };
        println!(
            "The gateway is replaced when its work is done ({deployer}, log {}).",
            home.join("logs/gateway-restart.log").display()
        );
        return Ok(());
    }

    let replaced = replace_gateway(&pid_path, &home, &binary, VERIFY_TIMEOUT).await;
    let text = match &replaced {
        Ok(Replaced::New { pid }) => format!("Gateway restarted (PID {pid})."),
        Ok(Replaced::RolledBack { pid, reason }) => format!(
            "The new gateway did not start: {reason}. The previous one runs again (PID {pid})."
        ),
        Err(e) => format!("Gateway restart failed: {e}"),
    };
    tell_session_topic(&cli, &text).await;
    match replaced {
        Ok(Replaced::New { .. }) => {
            println!("{text}");
            Ok(())
        }
        _ => Err(AgentError::Io(text)),
    }
}

#[cfg(not(unix))]
async fn run_gateway_replace(
    _cli: Cli,
    _action: Option<String>,
    _binary: Option<PathBuf>,
    _deploy: bool,
) -> Result<(), AgentError> {
    Err(AgentError::Config(
        "gateway restart --detach is not supported on this platform".into(),
    ))
}

/// Tell the result of a restart in the topic whose session asked for it. Without a topic only
/// the log has it.
#[cfg(unix)]
async fn tell_session_topic(cli: &Cli, text: &str) {
    use hermes_cli::gateway_restart::{report_target, SESSION_TOPIC_ENV};
    use hermes_cli::live_messaging::{send_telegram_text, telegram_adapter_for_send};

    let topic = std::env::var(SESSION_TOPIC_ENV).ok();
    let Some(target) = report_target(topic.as_deref()) else {
        println!("No topic to tell the result to ({SESSION_TOPIC_ENV}).");
        return;
    };
    let sent = async {
        let adapter = telegram_adapter_for_send(&load_gateway_config(cli)?)?;
        send_telegram_text(&adapter, target, text).await
    };
    if let Err(e) = sent.await {
        eprintln!("The result did not reach {target}: {e}");
    }
}

/// A gateway that an agent starts is no part of the chat session of that agent: drop the session
/// variables that it inherits, also those of the Python Hermes.
fn leave_outer_session() {
    use hermes_core::session_topic::{SESSION_CHAT_ENV, SESSION_TOPIC_ENV};
    for (name, _) in std::env::vars_os() {
        let Some(name) = name.to_str() else { continue };
        // `HERMES_SESSION_SEARCH_*` are settings, not the state of a session.
        let session =
            name.starts_with("HERMES_SESSION_") && !name.starts_with("HERMES_SESSION_SEARCH_");
        if session || name == SESSION_TOPIC_ENV || name == SESSION_CHAT_ENV {
            std::env::remove_var(name);
        }
    }
}

/// Handle `hermes gateway [action]`.
async fn run_gateway(cli: Cli, action: Option<String>) -> Result<(), AgentError> {
    let config = load_gateway_config(&cli)?;

    match action.as_deref() {
        Some("setup") => {
            run_gateway_setup(&cli).await?;
        }
        None | Some("start") | Some("restart") => {
            let pid_path = gateway_pid_path_for_cli(&cli);
            // Two pollers of one bot get errors: the old process goes first.
            if action.as_deref() == Some("restart") {
                // A bot that replaces a running one answers the messages that came during
                // the restart. Without an old bot this is a plain start: they are dropped.
                if read_gateway_pid(&pid_path).is_some_and(gateway_pid_is_alive) {
                    std::env::set_var(hermes_gateway::platforms::telegram::KEEP_WAITING_ENV, "1");
                }
                stop_gateway(&pid_path).await?;
            }
            leave_outer_session();
            println!("Starting Hermes Gateway...");
            if let Some(pid) = read_gateway_pid(&pid_path) {
                if gateway_pid_is_alive(pid) {
                    println!(
                        "Gateway already appears to be running (PID {}, file {}). Stop it first or remove a stale PID file.",
                        pid,
                        pid_path.display()
                    );
                    return Ok(());
                }
                let _ = std::fs::remove_file(&pid_path);
            }
            let res = run_gateway_runtime(&cli, &config, &pid_path).await;
            remove_pid_file(&pid_path, std::process::id());
            return res;
        }
        Some("status") => {
            let pid_path = gateway_pid_path_for_cli(&cli);
            match std::fs::read_to_string(&pid_path) {
                Ok(raw) => match raw.trim().parse::<u32>() {
                    Ok(pid) if gateway_pid_is_alive(pid) => {
                        println!(
                            "Gateway status: running (PID {}, file {})",
                            pid,
                            pid_path.display()
                        );
                    }
                    Ok(pid) => {
                        println!(
                            "Gateway status: not running (stale PID {} in {})",
                            pid,
                            pid_path.display()
                        );
                    }
                    Err(_) => {
                        println!("Gateway status: invalid PID file at {}", pid_path.display());
                    }
                },
                Err(_) => {
                    println!("Gateway status: not running (no PID file; start with `hermes gateway start`)");
                }
            }
        }
        Some("stop") => stop_gateway(&gateway_pid_path_for_cli(&cli)).await?,
        Some(other) => {
            println!(
                "Unknown gateway action: {}. Use 'start', 'stop', 'restart', or 'status'.",
                other
            );
        }
    }
    Ok(())
}

/// Stop the gateway of `pid_path` and return when its process is gone.
async fn stop_gateway(pid_path: &Path) -> Result<(), AgentError> {
    let Some(pid) = read_gateway_pid(pid_path) else {
        println!("Gateway stop: no PID file (nothing to stop).");
        return Ok(());
    };
    if !gateway_pid_is_alive(pid) {
        let _ = std::fs::remove_file(pid_path);
        println!(
            "Gateway stop: process {} not running; removed stale PID file {}.",
            pid,
            pid_path.display()
        );
        return Ok(());
    }
    gateway_pid_terminate(pid)
        .map_err(|e| AgentError::Io(format!("gateway stop: cannot signal PID {pid}: {e}")))?;
    println!("Sent SIGTERM to gateway PID {}.", pid);
    // The bot gives its running turns time to end before it exits.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    while gateway_pid_is_alive(pid) {
        if tokio::time::Instant::now() > deadline {
            return Err(AgentError::Io(format!(
                "gateway PID {pid} still runs after 30 seconds"
            )));
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    remove_pid_file(pid_path, pid);
    println!("Gateway stopped.");
    Ok(())
}

/// Run the gateway sidecars (cron scheduler + cron completion webhooks)
/// until SIGINT or SIGTERM. SIGUSR1 ends it at the first moment without running work; until
/// then it takes new messages as before.
///
/// The caller owns the PID file lifecycle: this function writes it before
/// entering the loop, and the caller removes it on every exit path.
async fn run_gateway_runtime(
    cli: &Cli,
    config: &hermes_config::GatewayConfig,
    pid_path: &Path,
) -> Result<(), AgentError> {
    // Install signal handlers before the PID file exists: once the file
    // marks the gateway as ready, SIGINT must shut it down gracefully.
    #[cfg(unix)]
    let (mut sigint, mut sigterm, mut sigusr1) = {
        use tokio::signal::unix::{signal, SignalKind};
        (
            signal(SignalKind::interrupt())
                .map_err(|e| AgentError::Io(format!("install SIGINT handler: {}", e)))?,
            signal(SignalKind::terminate())
                .map_err(|e| AgentError::Io(format!("install SIGTERM handler: {}", e)))?,
            signal(SignalKind::user_defined1())
                .map_err(|e| AgentError::Io(format!("install SIGUSR1 handler: {}", e)))?,
        )
    };

    if let Some(parent) = pid_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| AgentError::Io(format!("create {}: {}", parent.display(), e)))?;
    }
    #[cfg(unix)]
    hermes_cli::gateway_restart::forget_request(pid_path);
    std::fs::write(pid_path, format!("{}\n", std::process::id()))
        .map_err(|e| AgentError::Io(format!("failed to write PID file: {}", e)))?;

    let mut sidecar = CronSidecar::start(cli, config).await?;
    let messaging =
        hermes_cli::gateway_runtime::start_messaging(std::sync::Arc::new(config.clone())).await?;
    sidecar.deliver_to_chats(Some(messaging.gateway.clone()), config);
    // A chat process that runs when the bot stops ends its turn and saves the chat itself.
    tokio::spawn(hermes_cli::topic_runner::continue_closed_chats(
        config.clone(),
    ));
    for (name, error) in &messaging.errors {
        eprintln!("Platform {name} not started: {error}");
    }

    println!(
        "Gateway running (PID {}). Cron scheduler active, platforms: {}; press Ctrl+C to stop.",
        std::process::id(),
        if messaging.registered.is_empty() {
            "none".to_string()
        } else {
            messaging.registered.join(", ")
        }
    );

    #[cfg(unix)]
    {
        let active_work = || {
            let mut work = messaging.active_work();
            let jobs = sidecar.scheduler.running_jobs();
            if jobs > 0 {
                work.push(format!("{jobs} cron job(s)"));
            }
            work
        };
        let home = hermes_state_root(cli);
        let asked_and_idle = async {
            loop {
                sigusr1.recv().await;
                // With a request of `--detach` this starts the deployer, which signals again.
                match hermes_cli::gateway_restart::hand_over(pid_path, &home) {
                    Ok(false) => break,
                    Ok(true) => tracing::info!("restart asked: the deployer is started"),
                    Err(e) => {
                        tracing::error!(error = %e, "restart asked: the deployer did not start")
                    }
                }
            }
            tracing::info!(work = %active_work().join(", "), "restart asked: the gateway leaves when it is idle");
            wait_idle(active_work, WAIT_WARNING).await;
        };
        tokio::select! {
            _ = sigint.recv() => {}
            _ = sigterm.recv() => {}
            _ = asked_and_idle => {}
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c()
        .await
        .map_err(|e| AgentError::Io(format!("wait for Ctrl+C: {}", e)))?;

    #[cfg(unix)]
    let second_signal = async {
        tokio::select! {
            _ = sigint.recv() => {}
            _ = sigterm.recv() => {}
        }
    };
    #[cfg(not(unix))]
    let second_signal = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    // The running turns end first, so that the chats keep what they did; a second signal
    // cuts the wait.
    messaging.stop(second_signal).await;
    sidecar.stop().await;
    Ok(())
}

/// Cron scheduler plus its completion-webhook delivery task, shared by
/// `hermes gateway start` and `hermes serve start`.
struct CronSidecar {
    scheduler: hermes_cron::CronScheduler,
    webhook_task: tokio::task::JoinHandle<()>,
    /// Finished jobs for the chats; `deliver_to_chats` takes it.
    chat_results: Option<tokio::sync::broadcast::Receiver<hermes_cron::CronCompletionEvent>>,
}

impl CronSidecar {
    /// Load persisted jobs under `$HERMES_HOME/cron` and start the scheduler.
    /// Completion events go to the webhooks registered in `webhooks.json`.
    async fn start(cli: &Cli, config: &hermes_config::GatewayConfig) -> Result<Self, AgentError> {
        let state_root = hermes_state_root(cli);
        let cron_dir = state_root.join("cron");
        std::fs::create_dir_all(&cron_dir)
            .map_err(|e| AgentError::Io(format!("cron dir {}: {}", cron_dir.display(), e)))?;

        let tools = hermes_cli::gateway_runtime::turn_registry(config).await;
        let mut scheduler = hermes_cron::cron_scheduler_for_config(cron_dir, config, &tools);

        let (completion_tx, mut completion_rx) = tokio::sync::broadcast::channel(64);
        let chat_results = completion_tx.subscribe();
        scheduler.set_completion_broadcast(completion_tx);

        let webhooks_json = state_root.join("webhooks.json");
        let webhook_client = hermes_cli::webhook_delivery::webhook_http_client()?;
        let webhook_task = tokio::spawn(async move {
            while let Ok(event) = completion_rx.recv().await {
                if let Err(e) = hermes_cli::webhook_delivery::deliver_cron_completion_to_webhooks(
                    &webhooks_json,
                    &event,
                    &webhook_client,
                )
                .await
                {
                    tracing::debug!("cron completion webhook delivery failed: {}", e);
                }
            }
        });

        scheduler
            .load_persisted_jobs()
            .await
            .map_err(cron_cli_error)?;
        scheduler.start().await;

        Ok(Self {
            scheduler,
            webhook_task,
            chat_results: Some(chat_results),
        })
    }

    /// Send finished jobs to their chats; `gateway` is `None` in a program without chats.
    fn deliver_to_chats(
        &mut self,
        gateway: Option<std::sync::Arc<hermes_gateway::Gateway>>,
        config: &hermes_config::GatewayConfig,
    ) {
        if let Some(finished) = self.chat_results.take() {
            tokio::spawn(hermes_cli::gateway_runtime::deliver_cron_results(
                gateway,
                config.clone(),
                finished,
            ));
        }
    }

    /// Stop the scheduler and give pending webhook deliveries up to 5 s.
    async fn stop(self) {
        self.scheduler.stop().await;
        drop(self.scheduler);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), self.webhook_task).await;
    }
}

async fn prompt_yes_no(question: &str, default_yes: bool) -> Result<bool, AgentError> {
    let hint = if default_yes { "[Y/n]" } else { "[y/N]" };
    let ans = prompt_line(format!("{question} {hint}: ")).await?;
    if ans.trim().is_empty() {
        return Ok(default_yes);
    }
    let v = ans.trim().to_ascii_lowercase();
    Ok(matches!(v.as_str(), "y" | "yes" | "1" | "true" | "on"))
}

fn parse_csv_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn normalize_gateway_platform_key(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "telegram" | "tg" => Some("telegram"),
        "weixin" | "wechat" | "wx" => Some("weixin"),
        "qq" | "qqbot" => Some("qqbot"),
        "discord" => Some("discord"),
        "slack" => Some("slack"),
        "matrix" => Some("matrix"),
        "mattermost" | "mm" => Some("mattermost"),
        "signal" => Some("signal"),
        "whatsapp" | "wa" => Some("whatsapp"),
        "dingtalk" => Some("dingtalk"),
        "feishu" | "lark" => Some("feishu"),
        "wecom" => Some("wecom"),
        "wecom_callback" | "wecom-callback" => Some("wecom_callback"),
        "bluebubbles" | "imessage" => Some("bluebubbles"),
        "email" => Some("email"),
        "sms" => Some("sms"),
        "homeassistant" | "ha" => Some("homeassistant"),
        "webhook" => Some("webhook"),
        "api_server" | "api-server" | "api" => Some("api_server"),
        _ => None,
    }
}

fn enabled_flag(platform: Option<&PlatformConfig>) -> &'static str {
    if platform.map(|p| p.enabled).unwrap_or(false) {
        "enabled"
    } else {
        "disabled"
    }
}

fn set_extra_string_if_nonempty(platform: &mut PlatformConfig, key: &str, value: &str) {
    let v = value.trim();
    if !v.is_empty() {
        platform
            .extra
            .insert(key.to_string(), serde_json::Value::String(v.to_string()));
    }
}

async fn configure_platform_basic_prompts(
    disk: &mut hermes_config::GatewayConfig,
    key: &str,
) -> Result<(), AgentError> {
    let p = disk
        .platforms
        .entry(key.to_string())
        .or_insert_with(PlatformConfig::default);
    p.enabled = true;

    match key {
        "discord" => {
            let token = prompt_line("Discord bot token: ").await?;
            if !token.trim().is_empty() {
                p.token = Some(token.trim().to_string());
            }
            let app_id = prompt_line("Discord application_id (optional): ").await?;
            set_extra_string_if_nonempty(p, "application_id", &app_id);
            let allowed =
                prompt_line("Discord allowed users (comma-separated, optional): ").await?;
            if !allowed.trim().is_empty() {
                p.allowed_users = parse_csv_list(&allowed);
            }
            let home = prompt_line("Discord home channel (optional): ").await?;
            if !home.trim().is_empty() {
                p.home_channel = Some(home.trim().to_string());
            }
        }
        "slack" => {
            let token = prompt_line("Slack bot token (xoxb-...): ").await?;
            if !token.trim().is_empty() {
                p.token = Some(token.trim().to_string());
            }
            let app_token = prompt_line("Slack app token (xapp-..., optional): ").await?;
            set_extra_string_if_nonempty(p, "app_token", &app_token);
            let socket_mode = prompt_yes_no("Slack use socket_mode?", true).await?;
            p.extra.insert(
                "socket_mode".to_string(),
                serde_json::Value::Bool(socket_mode),
            );
        }
        "matrix" => {
            let homeserver =
                prompt_line("Matrix homeserver_url (e.g. https://matrix.org): ").await?;
            set_extra_string_if_nonempty(p, "homeserver_url", &homeserver);
            let user_id = prompt_line("Matrix user_id (e.g. @bot:matrix.org): ").await?;
            set_extra_string_if_nonempty(p, "user_id", &user_id);
            let token = prompt_line("Matrix access token: ").await?;
            if !token.trim().is_empty() {
                p.token = Some(token.trim().to_string());
            }
            let room = prompt_line("Matrix home room_id (optional): ").await?;
            set_extra_string_if_nonempty(p, "room_id", &room);
        }
        "mattermost" => {
            let server_url = prompt_line("Mattermost server_url: ").await?;
            set_extra_string_if_nonempty(p, "server_url", &server_url);
            let token = prompt_line("Mattermost bot token: ").await?;
            if !token.trim().is_empty() {
                p.token = Some(token.trim().to_string());
            }
            let team_id = prompt_line("Mattermost team_id (optional): ").await?;
            set_extra_string_if_nonempty(p, "team_id", &team_id);
            let home = prompt_line("Mattermost home channel (optional): ").await?;
            if !home.trim().is_empty() {
                p.home_channel = Some(home.trim().to_string());
            }
        }
        "signal" => {
            let account = prompt_line("Signal phone_number/account (e.g. +15551234567): ").await?;
            set_extra_string_if_nonempty(p, "phone_number", &account);
            let api_url = prompt_line("Signal api_url (default http://localhost:8080): ").await?;
            set_extra_string_if_nonempty(p, "api_url", &api_url);
        }
        "whatsapp" => {
            let token = prompt_line("WhatsApp Cloud API token: ").await?;
            if !token.trim().is_empty() {
                p.token = Some(token.trim().to_string());
            }
            let phone_id = prompt_line("WhatsApp phone_number_id: ").await?;
            set_extra_string_if_nonempty(p, "phone_number_id", &phone_id);
            let verify = prompt_line("WhatsApp verify_token (optional): ").await?;
            set_extra_string_if_nonempty(p, "verify_token", &verify);
            let home = prompt_line("WhatsApp home channel (optional): ").await?;
            if !home.trim().is_empty() {
                p.home_channel = Some(home.trim().to_string());
            }
        }
        "dingtalk" => {
            let client_id = prompt_line("DingTalk client_id/appkey: ").await?;
            set_extra_string_if_nonempty(p, "client_id", &client_id);
            let client_secret = prompt_line("DingTalk client_secret: ").await?;
            set_extra_string_if_nonempty(p, "client_secret", &client_secret);
        }
        "feishu" => {
            let app_id = prompt_line("Feishu/Lark app_id: ").await?;
            set_extra_string_if_nonempty(p, "app_id", &app_id);
            let app_secret = prompt_line("Feishu/Lark app_secret: ").await?;
            set_extra_string_if_nonempty(p, "app_secret", &app_secret);
            let verify = prompt_line("Feishu verification_token (optional): ").await?;
            set_extra_string_if_nonempty(p, "verification_token", &verify);
            let encrypt_key = prompt_line("Feishu encrypt_key (optional): ").await?;
            set_extra_string_if_nonempty(p, "encrypt_key", &encrypt_key);
        }
        "wecom" => {
            let corp_id = prompt_line("WeCom corp_id: ").await?;
            set_extra_string_if_nonempty(p, "corp_id", &corp_id);
            let agent_id = prompt_line("WeCom agent_id: ").await?;
            set_extra_string_if_nonempty(p, "agent_id", &agent_id);
            let secret = prompt_line("WeCom secret: ").await?;
            set_extra_string_if_nonempty(p, "secret", &secret);
        }
        "wecom_callback" => {
            let corp_id = prompt_line("WeCom callback corp_id: ").await?;
            set_extra_string_if_nonempty(p, "corp_id", &corp_id);
            let corp_secret = prompt_line("WeCom callback corp_secret: ").await?;
            set_extra_string_if_nonempty(p, "corp_secret", &corp_secret);
            let agent_id = prompt_line("WeCom callback agent_id: ").await?;
            set_extra_string_if_nonempty(p, "agent_id", &agent_id);
            let token = prompt_line("WeCom callback token: ").await?;
            set_extra_string_if_nonempty(p, "token", &token);
            let aes = prompt_line("WeCom callback encoding_aes_key: ").await?;
            set_extra_string_if_nonempty(p, "encoding_aes_key", &aes);
            let host = prompt_line("WeCom callback host (default 0.0.0.0): ").await?;
            set_extra_string_if_nonempty(p, "host", &host);
            let port = prompt_line("WeCom callback port (default 8645): ").await?;
            if let Ok(v) = port.trim().parse::<u16>() {
                p.extra
                    .insert("port".to_string(), serde_json::Value::from(v));
            }
            let path = prompt_line("WeCom callback path (default /wecom/callback): ").await?;
            set_extra_string_if_nonempty(p, "path", &path);
        }
        "qqbot" => {
            let app_id = prompt_line("QQBot app_id: ").await?;
            set_extra_string_if_nonempty(p, "app_id", &app_id);
            let secret = prompt_line("QQBot client_secret: ").await?;
            set_extra_string_if_nonempty(p, "client_secret", &secret);
            let markdown = prompt_yes_no("QQBot markdown_support?", true).await?;
            p.extra.insert(
                "markdown_support".to_string(),
                serde_json::Value::Bool(markdown),
            );
        }
        "bluebubbles" => {
            let server_url = prompt_line("BlueBubbles server_url: ").await?;
            set_extra_string_if_nonempty(p, "server_url", &server_url);
            let password = prompt_line("BlueBubbles password: ").await?;
            set_extra_string_if_nonempty(p, "password", &password);
        }
        "email" => {
            let username = prompt_line("Email username/address: ").await?;
            set_extra_string_if_nonempty(p, "username", &username);
            let password = prompt_line("Email password/app password: ").await?;
            set_extra_string_if_nonempty(p, "password", &password);
            let imap_host = prompt_line("Email imap_host: ").await?;
            set_extra_string_if_nonempty(p, "imap_host", &imap_host);
            let smtp_host = prompt_line("Email smtp_host: ").await?;
            set_extra_string_if_nonempty(p, "smtp_host", &smtp_host);
            let imap_port = prompt_line("Email imap_port (default 993): ").await?;
            if let Ok(v) = imap_port.trim().parse::<u16>() {
                p.extra
                    .insert("imap_port".to_string(), serde_json::Value::from(v));
            }
            let smtp_port = prompt_line("Email smtp_port (default 587): ").await?;
            if let Ok(v) = smtp_port.trim().parse::<u16>() {
                p.extra
                    .insert("smtp_port".to_string(), serde_json::Value::from(v));
            }
        }
        "sms" => {
            let sid = prompt_line("Twilio account_sid: ").await?;
            set_extra_string_if_nonempty(p, "account_sid", &sid);
            let auth = prompt_line("Twilio auth_token: ").await?;
            set_extra_string_if_nonempty(p, "auth_token", &auth);
            let from = prompt_line("Twilio from_number (E.164): ").await?;
            set_extra_string_if_nonempty(p, "from_number", &from);
        }
        "homeassistant" => {
            let base_url =
                prompt_line("HomeAssistant base_url (e.g. http://127.0.0.1:8123): ").await?;
            set_extra_string_if_nonempty(p, "base_url", &base_url);
            let token = prompt_line("HomeAssistant long_lived_token: ").await?;
            if !token.trim().is_empty() {
                p.token = Some(token.trim().to_string());
            }
            let webhook_id = prompt_line("HomeAssistant webhook_id (optional): ").await?;
            set_extra_string_if_nonempty(p, "webhook_id", &webhook_id);
        }
        "webhook" => {
            let secret = prompt_line("Webhook secret: ").await?;
            set_extra_string_if_nonempty(p, "secret", &secret);
            let port = prompt_line("Webhook port (default 9000): ").await?;
            if let Ok(v) = port.trim().parse::<u16>() {
                p.extra
                    .insert("port".to_string(), serde_json::Value::from(v));
            }
            let path = prompt_line("Webhook path (default /webhook): ").await?;
            set_extra_string_if_nonempty(p, "path", &path);
        }
        "api_server" => {
            let host = prompt_line("API server host (default 0.0.0.0): ").await?;
            set_extra_string_if_nonempty(p, "host", &host);
            let port = prompt_line("API server port (default 8090): ").await?;
            if let Ok(v) = port.trim().parse::<u16>() {
                p.extra
                    .insert("port".to_string(), serde_json::Value::from(v));
            }
            let token = prompt_line("API server auth_token (optional): ").await?;
            set_extra_string_if_nonempty(p, "auth_token", &token);
        }
        _ => {}
    }
    Ok(())
}

async fn run_gateway_setup(cli: &Cli) -> Result<(), AgentError> {
    println!("Gateway setup wizard");
    println!("--------------------");
    let cfg_path = hermes_state_root(cli).join("config.yaml");
    let mut disk =
        load_user_config_file(&cfg_path).map_err(|e| AgentError::Config(e.to_string()))?;
    println!("This wizard configures messaging platforms in config.yaml.");
    println!("Current platform status:");
    for (k, label) in [
        ("weixin", "Weixin"),
        ("qqbot", "QQBot"),
        ("telegram", "Telegram"),
        ("discord", "Discord"),
        ("slack", "Slack"),
        ("matrix", "Matrix"),
        ("mattermost", "Mattermost"),
        ("whatsapp", "WhatsApp"),
        ("signal", "Signal"),
        ("dingtalk", "DingTalk"),
        ("feishu", "Feishu"),
        ("wecom", "WeCom"),
        ("wecom_callback", "WeCom Callback"),
        ("bluebubbles", "BlueBubbles"),
        ("email", "Email"),
        ("sms", "SMS"),
        ("homeassistant", "HomeAssistant"),
        ("webhook", "Webhook"),
        ("api_server", "API Server"),
    ] {
        println!("  - {:<13} {}", label, enabled_flag(disk.platforms.get(k)));
    }
    println!();
    println!("Examples: weixin,telegram   or   discord,slack,matrix");
    let raw = prompt_line(
        "Platforms to configure (comma-separated, empty defaults to weixin,telegram): ",
    )
    .await?;
    let mut selected: Vec<String> = if raw.trim().is_empty() {
        vec!["weixin".to_string(), "telegram".to_string()]
    } else {
        parse_csv_list(&raw)
            .into_iter()
            .filter_map(|k| normalize_gateway_platform_key(&k).map(|v| v.to_string()))
            .collect()
    };
    selected.sort();
    selected.dedup();
    if selected.is_empty() {
        println!("No valid platforms selected.");
        return Ok(());
    }

    for key in selected {
        println!();
        println!("Configuring {}...", key);
        match key.as_str() {
            "weixin" => {
                run_auth(
                    cli.clone(),
                    Some("login".to_string()),
                    Some("weixin".to_string()),
                    true,
                )
                .await?;
                disk = load_user_config_file(&cfg_path)
                    .map_err(|e| AgentError::Config(e.to_string()))?;
                let wx = disk
                    .platforms
                    .entry("weixin".to_string())
                    .or_insert_with(PlatformConfig::default);
                wx.enabled = true;
                println!("Direct message policy: 1)pairing 2)open 3)allowlist 4)disabled");
                let dm_choice = prompt_line("Choose [1-4] (default 1): ").await?;
                match dm_choice.trim() {
                    "2" => {
                        wx.extra
                            .insert("dm_policy".to_string(), serde_json::json!("open"));
                        wx.extra
                            .insert("allow_from".to_string(), serde_json::json!([]));
                    }
                    "3" => {
                        let ids = parse_csv_list(
                            &prompt_line("Allowed Weixin user IDs (comma-separated): ").await?,
                        );
                        wx.extra
                            .insert("dm_policy".to_string(), serde_json::json!("allowlist"));
                        wx.extra.insert(
                            "allow_from".to_string(),
                            serde_json::Value::Array(
                                ids.into_iter().map(serde_json::Value::String).collect(),
                            ),
                        );
                    }
                    "4" => {
                        wx.extra
                            .insert("dm_policy".to_string(), serde_json::json!("disabled"));
                        wx.extra
                            .insert("allow_from".to_string(), serde_json::json!([]));
                    }
                    _ => {
                        wx.extra
                            .insert("dm_policy".to_string(), serde_json::json!("pairing"));
                        wx.extra
                            .insert("allow_from".to_string(), serde_json::json!([]));
                    }
                }
                println!("Group policy: 1)disabled 2)open 3)allowlist");
                let group_choice = prompt_line("Choose [1-3] (default 1): ").await?;
                match group_choice.trim() {
                    "2" => {
                        wx.extra
                            .insert("group_policy".to_string(), serde_json::json!("open"));
                        wx.extra
                            .insert("group_allow_from".to_string(), serde_json::json!([]));
                    }
                    "3" => {
                        let ids = parse_csv_list(
                            &prompt_line("Allowed Weixin group IDs (comma-separated): ").await?,
                        );
                        wx.extra
                            .insert("group_policy".to_string(), serde_json::json!("allowlist"));
                        wx.extra.insert(
                            "group_allow_from".to_string(),
                            serde_json::Value::Array(
                                ids.into_iter().map(serde_json::Value::String).collect(),
                            ),
                        );
                    }
                    _ => {
                        wx.extra
                            .insert("group_policy".to_string(), serde_json::json!("disabled"));
                        wx.extra
                            .insert("group_allow_from".to_string(), serde_json::json!([]));
                    }
                }
                let home = prompt_line("Weixin home channel (optional): ").await?;
                if !home.trim().is_empty() {
                    wx.home_channel = Some(home.trim().to_string());
                }
            }
            "telegram" => {
                run_auth(
                    cli.clone(),
                    Some("login".to_string()),
                    Some("telegram".to_string()),
                    false,
                )
                .await?;
                disk = load_user_config_file(&cfg_path)
                    .map_err(|e| AgentError::Config(e.to_string()))?;
                let tg = disk
                    .platforms
                    .entry("telegram".to_string())
                    .or_insert_with(PlatformConfig::default);
                tg.enabled = true;
                let polling = prompt_yes_no("Telegram use polling mode?", true).await?;
                tg.extra
                    .insert("polling".to_string(), serde_json::Value::Bool(polling));
                if !polling {
                    let webhook_url = prompt_line("Telegram webhook URL: ").await?;
                    if !webhook_url.trim().is_empty() {
                        tg.webhook_url = Some(webhook_url.trim().to_string());
                    }
                }
                let home = prompt_line("Telegram home channel (optional): ").await?;
                if !home.trim().is_empty() {
                    tg.home_channel = Some(home.trim().to_string());
                }
            }
            other => configure_platform_basic_prompts(&mut disk, other).await?,
        }
    }

    validate_config(&disk).map_err(|e| AgentError::Config(e.to_string()))?;
    save_config_yaml(&cfg_path, &disk).map_err(|e| AgentError::Config(e.to_string()))?;

    println!();
    println!("Gateway setup complete.");
    println!("Config saved: {}", cfg_path.display());
    println!("Next step: `hermes gateway start`");
    Ok(())
}

#[cfg(test)]
async fn register_gateway_adapters(
    config: &hermes_config::GatewayConfig,
    gateway: Arc<Gateway>,
    sidecar_tasks: &mut Vec<tokio::task::JoinHandle<()>>,
) -> Result<hermes_gateway::platform_registry::RegistrationSummary, AgentError> {
    let summary =
        hermes_gateway::platform_registry::register_platforms(&gateway, config, sidecar_tasks)
            .await?;

    #[cfg(test)]
    {
        use async_trait::async_trait;
        use hermes_core::{GatewayError, ParseMode};

        struct NoopAdapter {
            name: &'static str,
        }

        #[async_trait]
        impl PlatformAdapter for NoopAdapter {
            async fn start(&self) -> Result<(), GatewayError> {
                Ok(())
            }
            async fn stop(&self) -> Result<(), GatewayError> {
                Ok(())
            }
            async fn send_message(
                &self,
                _chat_id: &str,
                _text: &str,
                _parse_mode: Option<ParseMode>,
            ) -> Result<(), GatewayError> {
                Ok(())
            }
            async fn edit_message(
                &self,
                _chat_id: &str,
                _message_id: &str,
                _text: &str,
            ) -> Result<(), GatewayError> {
                Ok(())
            }
            async fn send_file(
                &self,
                _chat_id: &str,
                _file_path: &str,
                _caption: Option<&str>,
            ) -> Result<(), GatewayError> {
                Ok(())
            }
            fn is_running(&self) -> bool {
                true
            }
            fn platform_name(&self) -> &str {
                self.name
            }
        }

        if let Some(qqbot) = config.platforms.get("qqbot") {
            let ready = qqbot.enabled
                && hermes_config::extra_string(qqbot, "app_id").is_some()
                && hermes_config::extra_string(qqbot, "client_secret").is_some();
            if ready && !summary.registered.iter().any(|n| n == "qqbot") {
                gateway
                    .register_adapter("qqbot", Arc::new(NoopAdapter { name: "qqbot" }))
                    .await;
            }
        }

        if let Some(wecom_cb) = config.platforms.get("wecom_callback") {
            let ready = wecom_cb.enabled
                && hermes_config::extra_string(wecom_cb, "corp_id").is_some()
                && hermes_config::extra_string(wecom_cb, "corp_secret").is_some()
                && hermes_config::extra_string(wecom_cb, "agent_id").is_some()
                && platform_token_or_extra(wecom_cb).is_some()
                && hermes_config::extra_string(wecom_cb, "encoding_aes_key").is_some();
            if ready && !summary.registered.iter().any(|n| n == "wecom_callback") {
                gateway
                    .register_adapter(
                        "wecom_callback",
                        Arc::new(NoopAdapter {
                            name: "wecom_callback",
                        }),
                    )
                    .await;
            }
        }
    }

    Ok(summary)
}

/// Default auth provider: CLI arg, then `HERMES_AUTH_DEFAULT_PROVIDER`, then `openai`.
///
/// Set `HERMES_AUTH_DEFAULT_PROVIDER=telegram` if you primarily use the Telegram gateway.
fn resolve_auth_provider(provider: Option<String>) -> String {
    if let Some(raw) = provider.filter(|s| !s.trim().is_empty()) {
        return normalize_auth_provider(&raw);
    }

    if let Ok(pool) = std::env::var("HERMES_AUTH_PROVIDER_POOL") {
        for item in pool.split(',') {
            let item = item.trim();
            if !item.is_empty() {
                return normalize_auth_provider(item);
            }
        }
    }

    let raw = std::env::var("HERMES_AUTH_DEFAULT_PROVIDER")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "openai".to_string());
    normalize_auth_provider(&raw)
}

fn normalize_auth_provider(provider: &str) -> String {
    match provider.trim().to_ascii_lowercase().as_str() {
        "wechat" | "wx" => "weixin".to_string(),
        "qq" => "qqbot".to_string(),
        "tg" => "telegram".to_string(),
        "api-server" => "api_server".to_string(),
        "home-assistant" => "homeassistant".to_string(),
        "wecom-callback" => "wecom_callback".to_string(),
        "mm" => "mattermost".to_string(),
        "github-copilot" => "copilot".to_string(),
        "codex" => "openai-codex".to_string(),
        other => other.to_string(),
    }
}

fn gateway_platform_provider_key(provider: &str) -> Option<&'static str> {
    match provider {
        "discord" => Some("discord"),
        "slack" => Some("slack"),
        "matrix" => Some("matrix"),
        "mattermost" => Some("mattermost"),
        "signal" => Some("signal"),
        "whatsapp" => Some("whatsapp"),
        "dingtalk" => Some("dingtalk"),
        "feishu" => Some("feishu"),
        "wecom" => Some("wecom"),
        "wecom_callback" => Some("wecom_callback"),
        "qqbot" | "qq" => Some("qqbot"),
        "bluebubbles" => Some("bluebubbles"),
        "email" => Some("email"),
        "sms" => Some("sms"),
        "homeassistant" => Some("homeassistant"),
        "webhook" => Some("webhook"),
        "api_server" => Some("api_server"),
        _ => None,
    }
}

fn is_weixin_provider(provider: &str) -> bool {
    provider == "weixin"
}

fn is_truthy(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

async fn telegram_bot_token_from_env_or_prompt() -> Result<String, AgentError> {
    if let Ok(t) = std::env::var("TELEGRAM_BOT_TOKEN") {
        let t = t.trim().to_string();
        if !t.is_empty() {
            return Ok(t);
        }
    }
    let line = tokio::task::spawn_blocking(|| {
        use std::io::{self, Write};
        print!("Enter Telegram bot token (from @BotFather): ");
        let _ = io::stdout().flush();
        let mut buf = String::new();
        io::stdin().read_line(&mut buf).map(|_| buf)
    })
    .await
    .map_err(|e| AgentError::Io(format!("telegram token prompt: {e}")))?
    .map_err(|e| AgentError::Io(format!("stdin: {e}")))?;
    let t = line.trim().to_string();
    if t.is_empty() {
        return Err(AgentError::Config(
            "Telegram bot token cannot be empty (set TELEGRAM_BOT_TOKEN or paste token)".into(),
        ));
    }
    Ok(t)
}

async fn weixin_account_id_from_env_or_prompt() -> Result<String, AgentError> {
    if let Ok(v) = std::env::var("WEIXIN_ACCOUNT_ID") {
        let v = v.trim().to_string();
        if !v.is_empty() {
            return Ok(v);
        }
    }
    let line = tokio::task::spawn_blocking(|| {
        use std::io::{self, Write};
        print!("Enter Weixin account_id (个人号 wxid/账号标识): ");
        let _ = io::stdout().flush();
        let mut buf = String::new();
        io::stdin().read_line(&mut buf).map(|_| buf)
    })
    .await
    .map_err(|e| AgentError::Io(format!("weixin account_id prompt: {e}")))?
    .map_err(|e| AgentError::Io(format!("stdin: {e}")))?;
    let v = line.trim().to_string();
    if v.is_empty() {
        return Err(AgentError::Config(
            "Weixin account_id cannot be empty (set WEIXIN_ACCOUNT_ID or input manually)".into(),
        ));
    }
    Ok(v)
}

fn weixin_account_file_path(account_id: &str) -> PathBuf {
    hermes_home()
        .join("weixin")
        .join("accounts")
        .join(format!("{account_id}.json"))
}

fn load_persisted_weixin_token(account_id: &str) -> Option<String> {
    let p = weixin_account_file_path(account_id);
    let s = std::fs::read_to_string(p).ok()?;
    let v: serde_json::Value = serde_json::from_str(&s).ok()?;
    v.get("token")
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(String::from)
}

fn save_persisted_weixin_account(
    account_id: &str,
    token: &str,
    base_url: Option<&str>,
    user_id: Option<&str>,
) -> Result<(), AgentError> {
    let p = weixin_account_file_path(account_id);
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| AgentError::Io(format!("create weixin account dir: {e}")))?;
    }
    let payload = serde_json::json!({
        "token": token,
        "base_url": base_url.unwrap_or(""),
        "user_id": user_id.unwrap_or(""),
        "saved_at": chrono::Utc::now().to_rfc3339(),
    });
    hermes_config::write_secret_file(&p, payload.to_string())
        .map_err(|e| AgentError::Io(format!("write weixin account file {}: {e}", p.display())))?;
    Ok(())
}

async fn weixin_token_from_env_or_prompt(account_id: &str) -> Result<String, AgentError> {
    if let Ok(v) = std::env::var("WEIXIN_TOKEN") {
        let v = v.trim().to_string();
        if !v.is_empty() {
            return Ok(v);
        }
    }
    if let Some(v) = load_persisted_weixin_token(account_id) {
        return Ok(v);
    }
    let line = tokio::task::spawn_blocking(|| {
        use std::io::{self, Write};
        print!("Enter Weixin iLink token (WEIXIN_TOKEN): ");
        let _ = io::stdout().flush();
        let mut buf = String::new();
        io::stdin().read_line(&mut buf).map(|_| buf)
    })
    .await
    .map_err(|e| AgentError::Io(format!("weixin token prompt: {e}")))?
    .map_err(|e| AgentError::Io(format!("stdin: {e}")))?;
    let v = line.trim().to_string();
    if v.is_empty() {
        return Err(AgentError::Config(
            "Weixin token cannot be empty (set WEIXIN_TOKEN / saved account file / input manually)"
                .into(),
        ));
    }
    Ok(v)
}

fn weixin_login_base_url_from_disk(disk: &hermes_config::GatewayConfig) -> String {
    if let Some(wx) = disk.platforms.get("weixin") {
        if let Some(v) = wx.extra.get("base_url").and_then(|v| v.as_str()) {
            let s = v.trim();
            if !s.is_empty() {
                return s.to_string();
            }
        }
    }
    if let Ok(v) = std::env::var("WEIXIN_BASE_URL") {
        let s = v.trim();
        if !s.is_empty() {
            return s.to_string();
        }
    }
    "https://ilinkai.weixin.qq.com".to_string()
}

fn weixin_login_endpoints_from_disk(disk: &hermes_config::GatewayConfig) -> (String, String) {
    let mut start_ep = "ilink/bot/get_bot_qrcode".to_string();
    let mut poll_ep = "ilink/bot/get_qrcode_status".to_string();
    if let Some(wx) = disk.platforms.get("weixin") {
        if let Some(v) = wx
            .extra
            .get("qr_get_bot_qrcode_endpoint")
            .or_else(|| wx.extra.get("qr_start_endpoint"))
            .and_then(|v| v.as_str())
        {
            let s = v.trim();
            if !s.is_empty() {
                start_ep = s.to_string();
            }
        }
        if let Some(v) = wx
            .extra
            .get("qr_get_qrcode_status_endpoint")
            .or_else(|| wx.extra.get("qr_poll_endpoint"))
            .and_then(|v| v.as_str())
        {
            let s = v.trim();
            if !s.is_empty() {
                poll_ep = s.to_string();
            }
        }
    }
    (start_ep, poll_ep)
}

fn weixin_extract_string(v: &serde_json::Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(s) = v.get(*key).and_then(|x| x.as_str()) {
            let s = s.trim();
            if !s.is_empty() {
                return Some(s.to_string());
            }
        }
    }
    None
}

fn render_qr_to_terminal(data: &str) {
    let len = data.len();
    let side = (len as f64).sqrt().ceil() as usize;
    if side == 0 {
        println!("(empty QR data)");
        return;
    }
    let bytes = data.as_bytes();
    let is_dark = |row: usize, col: usize| -> bool {
        let idx = row * side + col;
        if idx < bytes.len() {
            bytes[idx] % 2 == 1
        } else {
            false
        }
    };
    let mut row = 0;
    while row < side {
        let mut line = String::new();
        for col in 0..side {
            let top = is_dark(row, col);
            let bottom = if row + 1 < side {
                is_dark(row + 1, col)
            } else {
                false
            };
            line.push(match (top, bottom) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            });
        }
        println!("  {}", line);
        row += 2;
    }
}

async fn weixin_qr_login_flow(
    base_url: &str,
    start_ep: &str,
    poll_ep: &str,
    _account_id_hint: Option<&str>,
) -> Result<(String, String, String, String), AgentError> {
    let initial_base = base_url.trim_end_matches('/').to_string();
    let client = reqwest::Client::new();
    async fn fetch_weixin_qr(
        client: &reqwest::Client,
        base: &str,
        start_ep: &str,
    ) -> Result<serde_json::Value, AgentError> {
        let url = format!(
            "{}/{}",
            base.trim_end_matches('/'),
            start_ep.trim_start_matches('/')
        );
        let resp = client
            .get(&url)
            .query(&[("bot_type", "3")])
            .timeout(std::time::Duration::from_secs(35))
            .send()
            .await
            .map_err(|e| AgentError::Io(format!("weixin qr get_bot_qrcode request: {e}")))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(AgentError::Config(format!(
                "weixin qr get_bot_qrcode failed ({}): {}",
                status, body
            )));
        }
        resp.json::<serde_json::Value>()
            .await
            .map_err(|e| AgentError::Io(format!("weixin qr get_bot_qrcode parse: {e}")))
    }

    let mut current_base = initial_base.clone();
    let mut qr_json = fetch_weixin_qr(&client, &current_base, start_ep).await?;
    let mut qrcode_value = weixin_extract_string(&qr_json, &["qrcode"])
        .ok_or_else(|| AgentError::Config("weixin qr response missing qrcode".to_string()))?;
    let mut qrcode_url =
        weixin_extract_string(&qr_json, &["qrcode_img_content"]).unwrap_or_default();
    let qr_scan_data = if !qrcode_url.trim().is_empty() {
        qrcode_url.clone()
    } else {
        qrcode_value.clone()
    };
    println!();
    if !qrcode_url.trim().is_empty() {
        println!("{}", qrcode_url);
    }
    render_qr_to_terminal(&qr_scan_data);
    println!();
    println!("请使用微信扫描二维码，并在手机端确认登录。");

    let poll_interval = std::time::Duration::from_secs(1);
    let timeout = std::time::Duration::from_secs(480);
    let started = std::time::Instant::now();
    let mut refresh_count = 0u8;
    loop {
        if started.elapsed() >= timeout {
            return Err(AgentError::Config(
                "weixin qr login timed out after 480s".to_string(),
            ));
        }
        tokio::time::sleep(poll_interval).await;
        let poll_url = format!(
            "{}/{}",
            current_base.trim_end_matches('/'),
            poll_ep.trim_start_matches('/')
        );
        let poll_resp = match client
            .get(&poll_url)
            .query(&[("qrcode", qrcode_value.as_str())])
            .timeout(std::time::Duration::from_secs(35))
            .send()
            .await
        {
            Ok(v) => v,
            Err(_) => continue,
        };
        if !poll_resp.status().is_success() {
            continue;
        }
        let poll_json: serde_json::Value = match poll_resp.json().await {
            Ok(v) => v,
            Err(_) => continue,
        };
        let status = weixin_extract_string(&poll_json, &["status"])
            .unwrap_or_else(|| "wait".to_string())
            .to_ascii_lowercase();
        match status.as_str() {
            "wait" => {}
            "scaned" => {
                println!("已扫码，请在微信里确认...");
            }
            "scaned_but_redirect" => {
                if let Some(redirect_host) =
                    weixin_extract_string(&poll_json, &["redirect_host"]).filter(|s| !s.is_empty())
                {
                    current_base = format!("https://{}", redirect_host);
                }
            }
            "expired" => {
                refresh_count = refresh_count.saturating_add(1);
                if refresh_count > 3 {
                    return Err(AgentError::Config(
                        "weixin qr expired too many times".to_string(),
                    ));
                }
                println!("二维码已过期，正在刷新... ({}/3)", refresh_count);
                qr_json = fetch_weixin_qr(&client, &initial_base, start_ep).await?;
                qrcode_value = weixin_extract_string(&qr_json, &["qrcode"]).ok_or_else(|| {
                    AgentError::Config("weixin qr refresh missing qrcode".to_string())
                })?;
                qrcode_url =
                    weixin_extract_string(&qr_json, &["qrcode_img_content"]).unwrap_or_default();
                let refreshed_qr = if !qrcode_url.trim().is_empty() {
                    qrcode_url.clone()
                } else {
                    qrcode_value.clone()
                };
                if !qrcode_url.trim().is_empty() {
                    println!("{}", qrcode_url);
                }
                render_qr_to_terminal(&refreshed_qr);
            }
            "confirmed" => {
                let account_id = weixin_extract_string(&poll_json, &["ilink_bot_id", "account_id"])
                    .unwrap_or_default();
                let token =
                    weixin_extract_string(&poll_json, &["bot_token", "token"]).unwrap_or_default();
                let resolved_base_url =
                    weixin_extract_string(&poll_json, &["baseurl"]).unwrap_or(initial_base.clone());
                let user_id = weixin_extract_string(&poll_json, &["ilink_user_id", "user_id"])
                    .unwrap_or_default();
                if account_id.trim().is_empty() || token.trim().is_empty() {
                    return Err(AgentError::Config(
                        "weixin qr confirmed but payload missing ilink_bot_id/bot_token"
                            .to_string(),
                    ));
                }
                return Ok((account_id, token, resolved_base_url, user_id));
            }
            _ => {}
        }
    }
}

fn print_llm_status(
    cli: &Cli,
    provider: &str,
    config: &hermes_config::GatewayConfig,
) -> Result<(), AgentError> {
    let cfg = config.llm_providers.get(provider);
    let source = if cfg.is_some_and(|p| p.key_cmd.is_some()) {
        "key_cmd".to_owned()
    } else if provider_api_key_from_env(provider).is_some() {
        "env".to_owned()
    } else if hermes_agent::agent_builder::configured_key(config, provider).is_some() {
        "config".to_owned()
    } else if let Some((store, cred)) = auth::lookup(&hermes_state_root(cli), provider)? {
        let expires = cred
            .expires_at
            .map(|at| at.to_rfc3339())
            .unwrap_or_else(|| "none".into());
        let state = match (cred.is_expired(0), cred.can_refresh()) {
            (true, true) => "refresh on next request",
            (true, false) => "expired",
            _ => "stored",
        };
        format!("{} expires={expires} ({state})", store.path.display())
    } else {
        "none".into()
    };
    let model = format!("{provider}:model");
    let available = hermes_agent::agent_builder::validate_provider(config, &model);
    println!(
        "{provider}: source={source} credential_present={}",
        available.is_ok()
    );
    if let Err(e) = available {
        println!("  {e}");
    }
    Ok(())
}

fn print_auth_status_matrix(cli: &Cli) -> Result<(), AgentError> {
    let cfg_path = hermes_state_root(cli).join("config.yaml");
    let disk = load_user_config_file(&cfg_path).map_err(|e| AgentError::Config(e.to_string()))?;

    println!("Auth status matrix:");
    println!("-------------------");

    let config =
        load_config(cli.config_dir.as_deref()).map_err(|e| AgentError::Config(e.to_string()))?;
    let mut providers = std::collections::BTreeSet::from([
        "openai",
        "anthropic",
        "openai-codex",
        "openrouter",
        "copilot",
    ]);
    providers.extend(config.llm_providers.keys().map(String::as_str));
    for provider in providers {
        print_llm_status(cli, provider, &config)?;
    }

    for provider in [
        "telegram",
        "weixin",
        "discord",
        "slack",
        "qqbot",
        "wecom_callback",
    ] {
        let (enabled, cfg_token) = disk
            .platforms
            .get(provider)
            .map(|p| (p.enabled, platform_token_or_extra(p).is_some()))
            .unwrap_or((false, false));
        let env_present = match provider {
            "telegram" => std::env::var("TELEGRAM_BOT_TOKEN")
                .ok()
                .map(|v| !v.trim().is_empty())
                .unwrap_or(false),
            "weixin" => std::env::var("WEIXIN_TOKEN")
                .ok()
                .map(|v| !v.trim().is_empty())
                .unwrap_or(false),
            "qqbot" => {
                std::env::var("QQ_APP_ID")
                    .ok()
                    .map(|v| !v.trim().is_empty())
                    .unwrap_or(false)
                    && std::env::var("QQ_CLIENT_SECRET")
                        .ok()
                        .map(|v| !v.trim().is_empty())
                        .unwrap_or(false)
            }
            _ => false,
        };
        let (present, source) = if env_present {
            (true, "env")
        } else if cfg_token {
            (true, "config")
        } else {
            (false, "none")
        };
        println!(
            "  - {:<16} present={} source={} enabled={}",
            provider, present, source, enabled
        );
    }
    Ok(())
}

async fn run_auth(
    cli: Cli,
    action: Option<String>,
    provider: Option<String>,
    qr: bool,
) -> Result<(), AgentError> {
    let provider = resolve_auth_provider(provider);
    let home = hermes_state_root(&cli);
    let token_store = FileTokenStore::new(&home);
    match action.as_deref().unwrap_or("status") {
        "import" if provider == "openrouter" => {
            token_store.import_openrouter(&home).await?;
            println!(
                "Imported the OpenRouter key into {}",
                token_store.path.display()
            );
        }
        "import" => {
            return Err(AgentError::Config(
                "Usage: hermes-rs auth import openrouter".into(),
            ))
        }
        "login" if matches!(provider.as_str(), "anthropic" | "openai-codex") => {
            let cred = auth::flows::login(&provider, read_masked_line).await?;
            token_store.upsert(cred).await?;
            println!("Saved {provider} login in {}", token_store.path.display());
        }
        "login" | "login-key" => {
            if provider == "telegram" {
                // Same flow as Python Hermes: QR through the Nous onboarding service by default,
                // manual BotFather token when the env var is set or the user picks 2.
                let env_token = std::env::var("TELEGRAM_BOT_TOKEN")
                    .ok()
                    .filter(|t| !t.trim().is_empty());
                let auto = if env_token.is_some() {
                    None
                } else {
                    println!(
                        "\n  Telegram can be configured automatically with a managed bot:\n  [1] Automatic (scan QR → confirm in Telegram → done)\n  [2] Manual BotFather token"
                    );
                    if prompt_line("  Choice [1/2] (1): ").await?.trim() == "2" {
                        None
                    } else {
                        hermes_cli::telegram_onboarding::auto_setup().await
                    }
                };
                let (token, owner) = match auto {
                    Some(setup) => (setup.token, setup.owner_user_id),
                    None => (telegram_bot_token_from_env_or_prompt().await?, None),
                };
                let cfg_path = hermes_state_root(&cli).join("config.yaml");
                let mut disk = load_user_config_file(&cfg_path)
                    .map_err(|e| AgentError::Config(e.to_string()))?;
                let tg = disk
                    .platforms
                    .entry("telegram".to_string())
                    .or_insert_with(PlatformConfig::default);
                tg.token = Some(token);
                tg.enabled = true;
                if let Some(owner) = owner {
                    let owner = owner.to_string();
                    if !tg.allowed_users.contains(&owner) {
                        tg.allowed_users.push(owner.clone());
                    }
                    println!("Telegram: user {owner} is allowed to talk to the bot");
                }
                validate_config(&disk).map_err(|e| AgentError::Config(e.to_string()))?;
                save_config_yaml(&cfg_path, &disk)
                    .map_err(|e| AgentError::Config(e.to_string()))?;
                println!(
                    "Telegram: token saved and platform enabled in {}",
                    cfg_path.display()
                );
                return Ok(());
            }
            if is_weixin_provider(&provider) {
                let cfg_path = hermes_state_root(&cli).join("config.yaml");
                let mut disk = load_user_config_file(&cfg_path)
                    .map_err(|e| AgentError::Config(e.to_string()))?;
                let qr_preferred = qr
                    || std::env::var("HERMES_WEIXIN_QR_LOGIN")
                        .ok()
                        .map(|v| is_truthy(&v))
                        .unwrap_or(false);
                let mut account_id_opt = disk
                    .platforms
                    .get("weixin")
                    .and_then(|p| p.extra.get("account_id"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                let (account_id, token, qr_base_url, qr_user_id) = if qr_preferred {
                    let base_url = weixin_login_base_url_from_disk(&disk);
                    let (start_ep, poll_ep) = weixin_login_endpoints_from_disk(&disk);
                    match weixin_qr_login_flow(
                        &base_url,
                        &start_ep,
                        &poll_ep,
                        account_id_opt.as_deref(),
                    )
                    .await
                    {
                        Ok(pair) => pair,
                        Err(e) => {
                            println!("Weixin QR 登录失败，将回退到手动 token 输入: {}", e);
                            let fallback_account_id = if let Some(v) = account_id_opt.take() {
                                v
                            } else {
                                weixin_account_id_from_env_or_prompt().await?
                            };
                            let fallback_token =
                                weixin_token_from_env_or_prompt(&fallback_account_id).await?;
                            (fallback_account_id, fallback_token, base_url, String::new())
                        }
                    }
                } else {
                    let manual_account_id = if let Some(v) = account_id_opt.take() {
                        v
                    } else {
                        weixin_account_id_from_env_or_prompt().await?
                    };
                    let manual_token = weixin_token_from_env_or_prompt(&manual_account_id).await?;
                    let base_url = weixin_login_base_url_from_disk(&disk);
                    (manual_account_id, manual_token, base_url, String::new())
                };
                let wx = disk
                    .platforms
                    .entry("weixin".to_string())
                    .or_insert_with(PlatformConfig::default);
                wx.enabled = true;
                wx.token = Some(token.clone());
                wx.extra.insert(
                    "account_id".to_string(),
                    serde_json::Value::String(account_id.clone()),
                );
                if !qr_base_url.trim().is_empty() {
                    wx.extra.insert(
                        "base_url".to_string(),
                        serde_json::Value::String(qr_base_url.clone()),
                    );
                }
                save_persisted_weixin_account(
                    &account_id,
                    &token,
                    Some(qr_base_url.as_str()),
                    Some(qr_user_id.as_str()),
                )?;
                validate_config(&disk).map_err(|e| AgentError::Config(e.to_string()))?;
                save_config_yaml(&cfg_path, &disk)
                    .map_err(|e| AgentError::Config(e.to_string()))?;
                println!(
                    "Weixin: account_id/token saved and platform enabled in {}",
                    cfg_path.display()
                );
                return Ok(());
            }
            if let Some(platform_key) = gateway_platform_provider_key(&provider) {
                let cfg_path = hermes_state_root(&cli).join("config.yaml");
                let mut disk = load_user_config_file(&cfg_path)
                    .map_err(|e| AgentError::Config(e.to_string()))?;
                configure_platform_basic_prompts(&mut disk, platform_key).await?;
                validate_config(&disk).map_err(|e| AgentError::Config(e.to_string()))?;
                save_config_yaml(&cfg_path, &disk)
                    .map_err(|e| AgentError::Config(e.to_string()))?;
                println!(
                    "{}: config updated and platform enabled in {}",
                    platform_key,
                    cfg_path.display()
                );
                return Ok(());
            }
            if provider == "copilot" || provider == "github-copilot" {
                let access_token = hermes_cli::copilot_auth::start_copilot_device_flow().await?;
                token_store
                    .upsert(OAuthCredential {
                        provider: "copilot".to_string(),
                        access_token,
                        refresh_token: None,
                        token_type: "bearer".to_string(),
                        scope: None,
                        expires_at: None,
                    })
                    .await?;
                println!("GitHub device login complete; credential saved as provider 'copilot'.");
                return Ok(());
            }

            let access_token = resolve_llm_login_token(&cli, &provider).await?;
            token_store
                .upsert(OAuthCredential {
                    provider: provider.clone(),
                    access_token,
                    refresh_token: None,
                    token_type: "api_key".to_string(),
                    scope: None,
                    expires_at: None,
                })
                .await?;
            let msg = hermes_cli::auth::login(&provider).await?;
            println!("{}", msg);
        }
        "logout" => {
            if provider == "telegram" {
                let cfg_path = hermes_state_root(&cli).join("config.yaml");
                let mut disk = load_user_config_file(&cfg_path)
                    .map_err(|e| AgentError::Config(e.to_string()))?;
                if let Some(tg) = disk.platforms.get_mut("telegram") {
                    tg.token = None;
                    tg.enabled = false;
                }
                validate_config(&disk).map_err(|e| AgentError::Config(e.to_string()))?;
                save_config_yaml(&cfg_path, &disk)
                    .map_err(|e| AgentError::Config(e.to_string()))?;
                println!(
                    "Telegram: token cleared and platform disabled in {}",
                    cfg_path.display()
                );
                return Ok(());
            }
            if is_weixin_provider(&provider) {
                let cfg_path = hermes_state_root(&cli).join("config.yaml");
                let mut disk = load_user_config_file(&cfg_path)
                    .map_err(|e| AgentError::Config(e.to_string()))?;
                if let Some(wx) = disk.platforms.get_mut("weixin") {
                    wx.token = None;
                    wx.enabled = false;
                }
                validate_config(&disk).map_err(|e| AgentError::Config(e.to_string()))?;
                save_config_yaml(&cfg_path, &disk)
                    .map_err(|e| AgentError::Config(e.to_string()))?;
                println!(
                    "Weixin: token cleared and platform disabled in {} (account file retained)",
                    cfg_path.display()
                );
                return Ok(());
            }
            if let Some(platform_key) = gateway_platform_provider_key(&provider) {
                let cfg_path = hermes_state_root(&cli).join("config.yaml");
                let mut disk = load_user_config_file(&cfg_path)
                    .map_err(|e| AgentError::Config(e.to_string()))?;
                if let Some(p) = disk.platforms.get_mut(platform_key) {
                    p.enabled = false;
                    p.token = None;
                }
                validate_config(&disk).map_err(|e| AgentError::Config(e.to_string()))?;
                save_config_yaml(&cfg_path, &disk)
                    .map_err(|e| AgentError::Config(e.to_string()))?;
                println!(
                    "{}: disabled and token cleared in {}",
                    platform_key,
                    cfg_path.display()
                );
                return Ok(());
            }
            token_store.remove(&provider).await?;
            println!(
                "Cleared local login for {provider} at {}",
                token_store.path.display()
            );
            let config = load_config(cli.config_dir.as_deref())
                .map_err(|e| AgentError::Config(e.to_string()))?;
            print_llm_status(&cli, &provider, &config)?;
        }
        _ => {
            if provider == "all" || provider == "*" {
                print_auth_status_matrix(&cli)?;
                return Ok(());
            }
            if provider == "telegram" {
                let cfg_path = hermes_state_root(&cli).join("config.yaml");
                let disk = load_user_config_file(&cfg_path)
                    .map_err(|e| AgentError::Config(e.to_string()))?;
                let (has, en) = disk
                    .platforms
                    .get("telegram")
                    .map(|p| {
                        (
                            p.token
                                .as_deref()
                                .map(|t| !t.trim().is_empty())
                                .unwrap_or(false),
                            p.enabled,
                        )
                    })
                    .unwrap_or((false, false));
                println!(
                    "Telegram ({}): token_present={} enabled={}",
                    cfg_path.display(),
                    has,
                    en
                );
                return Ok(());
            }
            if is_weixin_provider(&provider) {
                let cfg_path = hermes_state_root(&cli).join("config.yaml");
                let disk = load_user_config_file(&cfg_path)
                    .map_err(|e| AgentError::Config(e.to_string()))?;
                let (account_id, has_cfg_token, enabled) = disk
                    .platforms
                    .get("weixin")
                    .map(|p| {
                        let account_id = p
                            .extra
                            .get("account_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let has_cfg_token = p
                            .token
                            .as_deref()
                            .map(|t| !t.trim().is_empty())
                            .unwrap_or(false);
                        (account_id, has_cfg_token, p.enabled)
                    })
                    .unwrap_or_else(|| ("".to_string(), false, false));
                let has_saved_token = if account_id.is_empty() {
                    false
                } else {
                    load_persisted_weixin_token(&account_id).is_some()
                };
                println!(
                    "Weixin ({}): account_id={} cfg_token_present={} saved_token_present={} enabled={}",
                    cfg_path.display(),
                    if account_id.is_empty() {
                        "(none)"
                    } else {
                        account_id.as_str()
                    },
                    has_cfg_token,
                    has_saved_token,
                    enabled
                );
                return Ok(());
            }
            if let Some(platform_key) = gateway_platform_provider_key(&provider) {
                let cfg_path = hermes_state_root(&cli).join("config.yaml");
                let disk = load_user_config_file(&cfg_path)
                    .map_err(|e| AgentError::Config(e.to_string()))?;
                let (enabled, token_present) = disk
                    .platforms
                    .get(platform_key)
                    .map(|p| (p.enabled, platform_token_or_extra(p).is_some()))
                    .unwrap_or((false, false));
                println!(
                    "{} ({}): credential_present={} enabled={}",
                    platform_key,
                    cfg_path.display(),
                    token_present,
                    enabled
                );
                return Ok(());
            }
            let config = load_config(cli.config_dir.as_deref())
                .map_err(|e| AgentError::Config(e.to_string()))?;
            print_llm_status(&cli, &provider, &config)?;
        }
    }
    Ok(())
}

fn cron_cli_error(e: CronError) -> AgentError {
    AgentError::Config(e.to_string())
}

async fn run_cron(
    cli: Cli,
    action: Option<String>,
    id: Option<String>,
    schedule: Option<String>,
    prompt: Option<String>,
) -> Result<(), AgentError> {
    let data_dir = hermes_state_root(&cli).join("cron");
    std::fs::create_dir_all(&data_dir)
        .map_err(|e| AgentError::Io(format!("cron dir {}: {}", data_dir.display(), e)))?;
    let sched = cron_scheduler_for_data_dir(data_dir.clone());

    match action.as_deref().unwrap_or("list") {
        "list" => {
            let jobs = sched.list_jobs().await;
            if jobs.is_empty() {
                println!("(no cron jobs in {})", data_dir.display());
                return Ok(());
            }
            println!("Cron jobs ({}):", data_dir.display());
            for j in jobs {
                let snippet: String = j.prompt.chars().take(48).collect();
                println!(
                    "  {}  [{}]  {:?}  next_run={:?}  {}",
                    j.id, j.schedule, j.status, j.next_run, snippet
                );
            }
        }
        "create" => {
            let schedule = schedule.unwrap_or_else(|| "0 * * * *".to_string());
            let prompt = prompt
                .ok_or_else(|| AgentError::Config("cron create: use --prompt \"...\"".into()))?;
            let job = hermes_cron::CronJob::new(schedule, prompt);
            let jid = sched.create_job(job).await.map_err(cron_cli_error)?;
            println!(
                "Created cron job id={} (persisted under {})",
                jid,
                data_dir.display()
            );
        }
        "delete" | "pause" | "resume" | "run" | "history" => {
            let act = action.as_deref().unwrap_or("cron");
            let jid = id
                .filter(|s| !s.is_empty())
                .ok_or_else(|| AgentError::Config(format!("{}: use --id <job-id>", act)))?;
            match act {
                "delete" => {
                    sched.remove_job(&jid).await.map_err(cron_cli_error)?;
                    println!("Deleted job {}", jid);
                }
                "pause" => {
                    sched.pause_job(&jid).await.map_err(cron_cli_error)?;
                    println!("Paused job {}", jid);
                }
                "resume" => {
                    sched.resume_job(&jid).await.map_err(cron_cli_error)?;
                    println!("Resumed job {}", jid);
                }
                "run" => {
                    // A run needs the real agent, not the stub that only edits jobs.
                    let config = load_gateway_config(&cli)?;
                    let tools = hermes_cli::gateway_runtime::turn_registry(&config).await;
                    let sched = hermes_cron::cron_scheduler_for_config(data_dir, &config, &tools);
                    let result = sched.run_job(&jid).await.map_err(cron_cli_error)?;
                    let json = serde_json::to_string_pretty(&result)
                        .unwrap_or_else(|_| format!("{result:#?}"));
                    println!("{}", json);
                }
                "history" => {
                    let job = sched
                        .get_job(&jid)
                        .await
                        .ok_or_else(|| AgentError::Config(format!("unknown job id: {}", jid)))?;
                    let json = serde_json::to_string_pretty(&job)
                        .map_err(|e| AgentError::Config(e.to_string()))?;
                    println!("{}", json);
                }
                _ => {
                    return Err(AgentError::Config(format!(
                        "internal: unexpected cron action '{}'",
                        act
                    )));
                }
            }
        }
        other => {
            return Err(AgentError::Config(format!(
                "Unknown cron action: {} (use list|create|delete|pause|resume|run|history)",
                other
            )));
        }
    }
    Ok(())
}

async fn prompt_line(prompt: impl Into<String>) -> Result<String, AgentError> {
    let prompt = prompt.into();
    let line = tokio::task::spawn_blocking(move || {
        use std::io::{self, Write};
        print!("{}", prompt);
        let _ = io::stdout().flush();
        let mut buf = String::new();
        io::stdin().read_line(&mut buf).map(|_| buf)
    })
    .await
    .map_err(|e| AgentError::Io(format!("stdin task: {}", e)))?
    .map_err(|e| AgentError::Io(format!("stdin: {}", e)))?;
    Ok(line.trim().to_string())
}

/// Resolve API key for `hermes auth login <provider>`: env → merged config → stdin.
async fn resolve_llm_login_token(cli: &Cli, provider: &str) -> Result<String, AgentError> {
    if let Some(k) = provider_api_key_from_env(provider) {
        return Ok(k);
    }
    let cfg =
        load_config(cli.config_dir.as_deref()).map_err(|e| AgentError::Config(e.to_string()))?;
    if let Some(k) = cfg
        .llm_providers
        .get(provider)
        .and_then(|c| c.api_key.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(k.to_string());
    }
    let fallback_var = format!("{}_API_KEY", provider.to_uppercase().replace('-', "_"));
    let msg = format!(
        "No API key in env or config for provider '{}'.\n\
         Set {} (see `hermes config set llm.{}.api_key ...`) or paste key now: ",
        provider, fallback_var, provider
    );
    let pasted = read_masked_line(&msg);
    if pasted.is_empty() {
        return Err(AgentError::Config(format!(
            "Missing API key for provider '{}'",
            provider
        )));
    }
    Ok(pasted)
}

async fn run_serve(
    cli: Cli,
    action: Option<String>,
    host: String,
    port: u16,
    no_gateway: bool,
    no_cron: bool,
) -> Result<(), AgentError> {
    match action.as_deref() {
        None | Some("start") => {
            let config = hermes_config::load_config(cli.config_dir.as_deref())
                .map_err(|e| AgentError::Config(e.to_string()))?;
            let addr: std::net::SocketAddr = format!("{}:{}", host, port)
                .parse()
                .map_err(|e| AgentError::Config(format!("invalid address: {}", e)))?;
            // Before the PID file and the cron sidecar: a refused start leaves nothing.
            hermes_server::check_bind(addr)?;

            let pid_path = serve_pid_path_for_cli(&cli);
            if let Some(pid) = read_gateway_pid(&pid_path) {
                if gateway_pid_is_alive(pid) {
                    println!(
                        "Serve already appears to be running (PID {}, file {}). Stop it first or remove a stale PID file.",
                        pid,
                        pid_path.display()
                    );
                    return Ok(());
                }
                let _ = std::fs::remove_file(&pid_path);
            }

            // Install signal handlers before the PID file exists: once it
            // marks the server as ready, SIGINT/SIGTERM must shut it down.
            #[cfg(unix)]
            let (mut sigint, mut sigterm) = {
                use tokio::signal::unix::{signal, SignalKind};
                (
                    signal(SignalKind::interrupt())
                        .map_err(|e| AgentError::Io(format!("install SIGINT handler: {}", e)))?,
                    signal(SignalKind::terminate())
                        .map_err(|e| AgentError::Io(format!("install SIGTERM handler: {}", e)))?,
                )
            };

            if let Some(parent) = pid_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::write(&pid_path, format!("{}\n", std::process::id()))
                .map_err(|e| AgentError::Io(format!("failed to write PID file: {}", e)))?;

            let cloud_mode = std::env::var("HERMES_CLOUD_MODE")
                .ok()
                .map(|v| is_truthy(&v))
                .unwrap_or(false);
            if cloud_mode {
                println!("Cloud mode is not available in engine-only hermes-server.");
                println!("Falling back to single-user API server mode.");
            }
            if !no_gateway {
                println!(
                    "Gateway platform adapters are not started by `hermes serve`; use `hermes gateway start`."
                );
            }
            let cron_sidecar = if no_cron {
                println!("Cron sidecar skipped (--no-cron).");
                None
            } else {
                match CronSidecar::start(&cli, &config).await {
                    Ok(mut sidecar) => {
                        sidecar.deliver_to_chats(None, &config);
                        Some(sidecar)
                    }
                    Err(e) => {
                        remove_pid_file(&pid_path, std::process::id());
                        return Err(e);
                    }
                }
            };
            println!("API server listening at http://{}", addr);

            let mut server = Box::pin(async move {
                let state = hermes_server::HttpServerState::build(config).await?;
                // `send_message` of a turn goes out through the configured platforms.
                hermes_cli::live_messaging::enable_live_messaging_tool(
                    &state.config,
                    &state.tool_registry,
                )
                .await;
                hermes_server::run_server_with_state(addr, state).await
            });
            #[cfg(unix)]
            let res = tokio::select! {
                res = &mut server => res,
                _ = sigint.recv() => {
                    // hermes-server handles Ctrl+C itself; let it finish, bounded.
                    match tokio::time::timeout(std::time::Duration::from_secs(5), &mut server).await {
                        Ok(res) => res,
                        Err(_) => Ok(()),
                    }
                }
                _ = sigterm.recv() => Ok(()),
            };
            #[cfg(not(unix))]
            let res = tokio::select! {
                res = &mut server => res,
                _ = tokio::signal::ctrl_c() => {
                    match tokio::time::timeout(std::time::Duration::from_secs(5), &mut server).await {
                        Ok(res) => res,
                        Err(_) => Ok(()),
                    }
                }
            };
            drop(server);
            if let Some(sidecar) = cron_sidecar {
                sidecar.stop().await;
            }
            remove_pid_file(&pid_path, std::process::id());
            res
        }
        Some("status") => {
            let pid_path = serve_pid_path_for_cli(&cli);
            match std::fs::read_to_string(&pid_path) {
                Ok(raw) => match raw.trim().parse::<u32>() {
                    Ok(pid) if gateway_pid_is_alive(pid) => {
                        println!(
                            "Serve status: running (PID {}, file {})",
                            pid,
                            pid_path.display()
                        );
                    }
                    Ok(pid) => {
                        println!(
                            "Serve status: not running (stale PID {} in {})",
                            pid,
                            pid_path.display()
                        );
                    }
                    Err(_) => {
                        println!("Serve status: invalid PID file at {}", pid_path.display());
                    }
                },
                Err(_) => {
                    println!(
                        "Serve status: not running (no PID file; start with `hermes serve start`)"
                    );
                }
            }
            Ok(())
        }
        Some("stop") => {
            let pid_path = serve_pid_path_for_cli(&cli);
            let Some(pid) = read_gateway_pid(&pid_path) else {
                println!("Serve stop: no PID file (nothing to stop).");
                return Ok(());
            };
            if !gateway_pid_is_alive(pid) {
                let _ = std::fs::remove_file(&pid_path);
                println!(
                    "Serve stop: process {} not running; removed stale PID file {}.",
                    pid,
                    pid_path.display()
                );
                return Ok(());
            }
            match gateway_pid_terminate(pid) {
                Ok(()) => {
                    println!("Sent SIGTERM to serve PID {}.", pid);
                    remove_pid_file(&pid_path, pid);
                    println!("Removed {}.", pid_path.display());
                }
                Err(e) => println!("Serve stop: failed to signal PID {}: {}", pid, e),
            }
            Ok(())
        }
        Some(other) => {
            println!(
                "Unknown serve action: {}. Use 'start', 'stop', or 'status'.",
                other
            );
            Ok(())
        }
    }
}

/// Persistent cloud credential cached on disk.
///
/// Mirrors the response from `/api/v1/auth/login` and the user's chosen base
/// URL so subsequent `hermes cloud ...` invocations don't need any env vars.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct StoredCloudCredential {
    base_url: String,
    access_token: String,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    user_id: Option<String>,
    #[serde(default)]
    tenant_id: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    saved_at: Option<chrono::DateTime<chrono::Utc>>,
}

fn cloud_credential_path() -> PathBuf {
    hermes_config::hermes_home().join("cloud_credentials.json")
}

fn load_cloud_credential() -> Option<StoredCloudCredential> {
    let path = cloud_credential_path();
    let raw = std::fs::read_to_string(&path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn save_cloud_credential(cred: &StoredCloudCredential) -> Result<(), AgentError> {
    let path = cloud_credential_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| AgentError::Io(format!("create config dir: {}", e)))?;
    }
    let body = serde_json::to_string_pretty(cred)
        .map_err(|e| AgentError::Config(format!("serialize credential: {}", e)))?;
    hermes_config::write_secret_file(&path, body)
        .map_err(|e| AgentError::Io(format!("write {}: {}", path.display(), e)))?;
    Ok(())
}

fn clear_cloud_credential() -> Result<bool, AgentError> {
    let path = cloud_credential_path();
    if !path.exists() {
        return Ok(false);
    }
    std::fs::remove_file(&path)
        .map_err(|e| AgentError::Io(format!("remove {}: {}", path.display(), e)))?;
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
async fn run_cloud(
    action: Option<String>,
    agent_id: Option<String>,
    prompt: Option<String>,
    env: Option<String>,
    attempts: Option<u8>,
    email: Option<String>,
    password: Option<String>,
    url_override: Option<String>,
    register: bool,
    once: bool,
    poll_interval_secs: u64,
    limit: u32,
    json: bool,
) -> Result<(), AgentError> {
    let action = action.unwrap_or_else(|| "list".to_string());

    // Resolution order (highest to lowest):
    //   env: HERMES_CLOUD_API_URL / HERMES_CLOUD_BASE_URL
    //   stored credential: ~/.hermes/cloud_credentials.json (from `cloud login`)
    //   default: http://127.0.0.1:8787
    let stored = load_cloud_credential();
    let base_url = std::env::var("HERMES_CLOUD_API_URL")
        .ok()
        .or_else(|| std::env::var("HERMES_CLOUD_BASE_URL").ok())
        .or_else(|| stored.as_ref().map(|c| c.base_url.clone()))
        .or_else(|| url_override.clone())
        .unwrap_or_else(|| "http://127.0.0.1:8787".to_string());
    let token = std::env::var("HERMES_CLOUD_TOKEN")
        .ok()
        .or_else(|| std::env::var("HERMES_AUTH_TOKEN").ok())
        .or_else(|| stored.as_ref().map(|c| c.access_token.clone()));

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(45))
        .build()
        .map_err(|e| AgentError::Io(format!("failed to initialize cloud HTTP client: {}", e)))?;

    let with_auth = |req: reqwest::RequestBuilder| {
        if let Some(t) = token.as_ref() {
            req.bearer_auth(t)
        } else {
            req
        }
    };

    match action.as_str() {
        "login" => {
            return cloud_login(&client, url_override, email, password, register).await;
        }
        "logout" => {
            return cloud_logout();
        }
        "whoami" => {
            return cloud_whoami(&client, &base_url, token.as_deref()).await;
        }
        "logs" => {
            let id = agent_id.ok_or_else(|| {
                AgentError::Config(
                    "Missing --agent-id. Usage: hermes cloud logs --agent-id <id>".into(),
                )
            })?;
            return cloud_logs(
                &client,
                &base_url,
                token.as_deref(),
                &id,
                once,
                poll_interval_secs,
                json,
            )
            .await;
        }
        _ => {}
    }

    match action.as_str() {
        "list" => {
            let req = with_auth(client.get(format!("{}/api/v1/agents", base_url)));
            let res = req
                .send()
                .await
                .map_err(|e| AgentError::Io(format!("cloud list request failed: {}", e)))?;
            if !res.status().is_success() {
                let status = res.status();
                let body = res.text().await.unwrap_or_default();
                return Err(AgentError::Io(format!(
                    "cloud list failed ({}): {}",
                    status, body
                )));
            }
            let data: serde_json::Value = res
                .json()
                .await
                .map_err(|e| AgentError::Io(format!("cloud list JSON parse failed: {}", e)))?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&data).unwrap_or_else(|_| data.to_string())
                );
                return Ok(());
            }
            let items = if let Some(arr) = data.as_array() {
                arr.clone()
            } else {
                data.get("sessions")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default()
            };
            println!(
                "Cloud agents: {} (showing up to {})",
                items.len().min(limit as usize),
                limit
            );
            for item in items.into_iter().take(limit as usize) {
                let id = item
                    .get("session_id")
                    .or_else(|| item.get("agent_id"))
                    .or_else(|| item.get("id"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("<unknown>");
                let status = item.get("status").and_then(|v| v.as_str()).unwrap_or("-");
                let model = item.get("model").and_then(|v| v.as_str()).unwrap_or("-");
                let updated = item
                    .get("updated_at")
                    .or_else(|| item.get("last_activity_at"))
                    .or_else(|| item.get("last_active_at"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("-");
                println!(
                    "  • {}  status={}  model={}  updated={}",
                    id, status, model, updated
                );
            }
            Ok(())
        }
        "status" => {
            let id = agent_id.ok_or_else(|| {
                AgentError::Config(
                    "Missing --agent-id. Usage: hermes cloud status --agent-id <id>".into(),
                )
            })?;
            let req = with_auth(client.get(format!("{}/api/v1/agents/{}/status", base_url, id)));
            let res = req
                .send()
                .await
                .map_err(|e| AgentError::Io(format!("cloud status request failed: {}", e)))?;
            if !res.status().is_success() {
                let status = res.status();
                let body = res.text().await.unwrap_or_default();
                return Err(AgentError::Io(format!(
                    "cloud status failed ({}): {}",
                    status, body
                )));
            }
            let data: serde_json::Value = res
                .json()
                .await
                .map_err(|e| AgentError::Io(format!("cloud status JSON parse failed: {}", e)))?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&data).unwrap_or_else(|_| data.to_string())
                );
            } else {
                println!(
                    "Cloud agent status ({}): {}",
                    id,
                    data.get("status")
                        .or_else(|| data.get("session").and_then(|v| v.get("status")))
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown")
                );
                println!(
                    "{}",
                    serde_json::to_string_pretty(&data).unwrap_or_else(|_| data.to_string())
                );
            }
            Ok(())
        }
        "exec" => {
            let prompt = prompt.ok_or_else(|| {
                AgentError::Config(
                    "Missing prompt. Usage: hermes cloud exec --agent-id <id> \"your task\"".into(),
                )
            })?;
            if let Some(n) = attempts {
                if !(1..=4).contains(&n) {
                    return Err(AgentError::Config(
                        "--attempts must be between 1 and 4".into(),
                    ));
                }
            }
            if env.is_some() || attempts.is_some() {
                println!(
                    "Note: --env/--attempts are accepted for Codex-style parity; this server may ignore them unless implemented."
                );
            }

            let target_agent_id = if let Some(id) = agent_id {
                id
            } else {
                let create_body = serde_json::json!({
                    "branch": "main",
                    "workspace_mode": "blank",
                    "startup_commands": []
                });
                let req = with_auth(
                    client
                        .post(format!("{}/api/v1/agents", base_url))
                        .json(&create_body),
                );
                let res = req.send().await.map_err(|e| {
                    AgentError::Io(format!("cloud exec create-agent request failed: {}", e))
                })?;
                if !res.status().is_success() {
                    let status = res.status();
                    let body = res.text().await.unwrap_or_default();
                    return Err(AgentError::Io(format!(
                        "cloud exec create-agent failed ({}): {}",
                        status, body
                    )));
                }
                let data: serde_json::Value = res.json().await.map_err(|e| {
                    AgentError::Io(format!("cloud exec create-agent JSON parse failed: {}", e))
                })?;
                data.get("session_id")
                    .or_else(|| data.get("agent_id"))
                    .or_else(|| data.get("id"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| {
                        AgentError::Io(
                            "cloud exec create-agent returned no session_id/agent_id/id".into(),
                        )
                    })?
                    .to_string()
            };

            let body = serde_json::json!({
                "text": prompt
            });
            let req = with_auth(
                client
                    .post(format!(
                        "{}/api/v1/agents/{}/messages",
                        base_url, target_agent_id
                    ))
                    .json(&body),
            );
            let res = req
                .send()
                .await
                .map_err(|e| AgentError::Io(format!("cloud exec request failed: {}", e)))?;
            if !res.status().is_success() {
                let status = res.status();
                let body = res.text().await.unwrap_or_default();
                return Err(AgentError::Io(format!(
                    "cloud exec failed ({}): {}",
                    status, body
                )));
            }
            let data: serde_json::Value = res
                .json()
                .await
                .map_err(|e| AgentError::Io(format!("cloud exec JSON parse failed: {}", e)))?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&data).unwrap_or_else(|_| data.to_string())
                );
            } else {
                println!("Cloud exec submitted to agent: {}", target_agent_id);
                if let Some(text) = data
                    .get("text")
                    .or_else(|| data.get("reply"))
                    .and_then(|v| v.as_str())
                {
                    println!("\n{}", text);
                } else {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&data).unwrap_or_else(|_| data.to_string())
                    );
                }
            }
            Ok(())
        }
        other => Err(AgentError::Config(format!(
            "Unknown cloud action: {}. Use 'list', 'exec', 'status', 'logs', \
             'login', 'logout', or 'whoami'.",
            other
        ))),
    }
}

async fn cloud_login(
    client: &reqwest::Client,
    url_override: Option<String>,
    email: Option<String>,
    password: Option<String>,
    register: bool,
) -> Result<(), AgentError> {
    let stored = load_cloud_credential();
    let base_url = url_override
        .or_else(|| std::env::var("HERMES_CLOUD_API_URL").ok())
        .or_else(|| std::env::var("HERMES_CLOUD_BASE_URL").ok())
        .or_else(|| stored.as_ref().map(|c| c.base_url.clone()))
        .unwrap_or_else(|| "http://127.0.0.1:8787".to_string());

    let email = match email {
        Some(v) if !v.trim().is_empty() => v.trim().to_string(),
        _ => prompt_line("Email: ").await?,
    };
    if email.is_empty() {
        return Err(AgentError::Config("email is required".into()));
    }
    let password = match password {
        Some(v) if !v.is_empty() => v,
        _ => prompt_line("Password: ").await?,
    };
    if password.is_empty() {
        return Err(AgentError::Config("password is required".into()));
    }

    let endpoint = if register {
        format!("{}/api/v1/auth/register", base_url.trim_end_matches('/'))
    } else {
        format!("{}/api/v1/auth/login", base_url.trim_end_matches('/'))
    };
    let body = serde_json::json!({ "email": email, "password": password });
    let res = client
        .post(&endpoint)
        .json(&body)
        .send()
        .await
        .map_err(|e| {
            AgentError::Io(format!(
                "cloud {} request failed: {}",
                if register { "register" } else { "login" },
                e
            ))
        })?;
    if !res.status().is_success() {
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        return Err(AgentError::Io(format!(
            "cloud {} failed ({}): {}",
            if register { "register" } else { "login" },
            status,
            text
        )));
    }
    let data: serde_json::Value = res
        .json()
        .await
        .map_err(|e| AgentError::Io(format!("cloud login response parse failed: {}", e)))?;
    let token = data
        .get("access_token")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AgentError::Io("cloud login response missing access_token".into()))?
        .to_string();
    let user = data.get("user");
    let cred = StoredCloudCredential {
        base_url: base_url.trim_end_matches('/').to_string(),
        access_token: token,
        email: user
            .and_then(|u| u.get("email"))
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .or(Some(email.clone())),
        user_id: user
            .and_then(|u| u.get("id"))
            .and_then(|v| v.as_str())
            .map(str::to_string),
        tenant_id: user
            .and_then(|u| u.get("tenant_id"))
            .and_then(|v| v.as_str())
            .map(str::to_string),
        expires_in: data.get("expires_in").and_then(|v| v.as_u64()),
        saved_at: Some(chrono::Utc::now()),
    };
    save_cloud_credential(&cred)?;
    println!(
        "Signed in to {} as {}",
        cred.base_url,
        cred.email.as_deref().unwrap_or(&email)
    );
    println!("Credential cached at {}", cloud_credential_path().display());
    Ok(())
}

fn cloud_logout() -> Result<(), AgentError> {
    let removed = clear_cloud_credential()?;
    if removed {
        println!("Signed out (removed {})", cloud_credential_path().display());
    } else {
        println!("No cloud credential cached.");
    }
    Ok(())
}

async fn cloud_logs(
    client: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
    agent_id: &str,
    once: bool,
    poll_interval_secs: u64,
    json: bool,
) -> Result<(), AgentError> {
    let endpoint = format!(
        "{}/api/v1/agents/{}/messages",
        base_url.trim_end_matches('/'),
        agent_id
    );
    let mut seen_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    let interval = std::time::Duration::from_secs(poll_interval_secs.max(1));
    let mut iteration = 0u64;
    loop {
        iteration += 1;
        let mut req = client.get(&endpoint);
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        let res = req
            .send()
            .await
            .map_err(|e| AgentError::Io(format!("cloud logs request failed: {}", e)))?;
        if !res.status().is_success() {
            let status = res.status();
            let body = res.text().await.unwrap_or_default();
            return Err(AgentError::Io(format!(
                "cloud logs failed ({}): {}",
                status, body
            )));
        }
        let data: serde_json::Value = res
            .json()
            .await
            .map_err(|e| AgentError::Io(format!("cloud logs parse failed: {}", e)))?;
        let messages = data
            .get("messages")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        for msg in messages.iter() {
            let id = msg
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if !id.is_empty() && !seen_ids.insert(id.clone()) {
                continue;
            }
            if json {
                println!(
                    "{}",
                    serde_json::to_string(msg).unwrap_or_else(|_| msg.to_string())
                );
                continue;
            }
            let role = msg.get("role").and_then(|v| v.as_str()).unwrap_or("?");
            let created = msg.get("created_at").and_then(|v| v.as_str()).unwrap_or("");
            let content = msg.get("content").and_then(|v| v.as_str()).unwrap_or("");
            let prefix = match role {
                "user" => "↑",
                "assistant" => "↓",
                _ => "•",
            };
            println!("{} [{}] {}: {}", prefix, created, role, content);
        }
        if once {
            if iteration == 1 && messages.is_empty() {
                println!("(no messages yet)");
            }
            return Ok(());
        }
        tokio::time::sleep(interval).await;
    }
}

async fn cloud_whoami(
    client: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
) -> Result<(), AgentError> {
    let Some(token) = token else {
        println!("Not signed in. Run `hermes cloud login` first.");
        return Ok(());
    };
    let res = client
        .get(format!("{}/api/v1/auth/me", base_url.trim_end_matches('/')))
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| AgentError::Io(format!("cloud whoami request failed: {}", e)))?;
    if !res.status().is_success() {
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        return Err(AgentError::Io(format!(
            "cloud whoami failed ({}): {}",
            status, text
        )));
    }
    let data: serde_json::Value = res
        .json()
        .await
        .map_err(|e| AgentError::Io(format!("cloud whoami parse failed: {}", e)))?;
    println!(
        "{}",
        serde_json::to_string_pretty(&data).unwrap_or_else(|_| data.to_string())
    );
    Ok(())
}

async fn run_dump(
    cli: Cli,
    session: Option<String>,
    output: Option<String>,
) -> Result<(), AgentError> {
    let home = cli
        .config_dir
        .as_deref()
        .map(std::path::PathBuf::from)
        .unwrap_or_else(hermes_config::hermes_home);
    let sessions_dir = home.join("sessions");
    let session = session.unwrap_or_else(|| "latest".to_string());
    let out = output.unwrap_or_else(|| format!("{}.dump.json", session));
    let payload = serde_json::json!({
        "session": session,
        "source_dir": sessions_dir,
        "note": "Session export scaffold"
    });
    std::fs::write(
        &out,
        serde_json::to_string_pretty(&payload).unwrap_or_default(),
    )
    .map_err(|e| AgentError::Io(format!("Failed to write dump: {}", e)))?;
    println!("Wrote dump to {}", out);
    Ok(())
}

fn run_completion(shell: Option<String>) -> Result<(), AgentError> {
    let mut cmd = Cli::command();
    let sh = match shell.as_deref().unwrap_or("zsh") {
        "bash" => CompletionShell::Bash,
        "fish" => CompletionShell::Fish,
        "powershell" => CompletionShell::PowerShell,
        "elvish" => CompletionShell::Elvish,
        _ => CompletionShell::Zsh,
    };
    generate(sh, &mut cmd, "hermes", &mut std::io::stdout());
    Ok(())
}

async fn run_uninstall(yes: bool) -> Result<(), AgentError> {
    let home = hermes_config::hermes_home();
    if !yes {
        println!("Uninstall is destructive. Re-run with `hermes uninstall --yes`.");
        return Ok(());
    }
    if home.exists() {
        // Beside the home, so the removal does not take the copy with it.
        let mut copy = home.clone().into_os_string();
        copy.push(format!(
            "-uninstall-{}.tar.gz",
            chrono::Local::now().format("%Y%m%d-%H%M%S")
        ));
        let copy = PathBuf::from(copy);
        hermes_cli::commands::backup_home(&home, &copy, false)?;
        println!(
            "Copy of chats and settings, without keys: {}",
            copy.display()
        );
        std::fs::remove_dir_all(&home)
            .map_err(|e| AgentError::Io(format!("Failed to remove {}: {}", home.display(), e)))?;
        println!("Removed {}", home.display());
    } else {
        println!("Nothing to uninstall.");
    }
    Ok(())
}

/// Handle `hermes lumio [action]`.
async fn run_lumio(action: Option<String>, model: Option<String>) -> Result<(), AgentError> {
    match action.as_deref() {
        None | Some("login") => {
            hermes_cli::lumio::setup(model.as_deref(), true).await?;
        }
        Some("logout") => {
            hermes_cli::lumio::clear_token();
            println!("✅ Lumio token removed.");
        }
        Some("status") => match hermes_cli::lumio::load_token() {
            Some(t) => {
                let user = if t.username.is_empty() {
                    "(unknown)"
                } else {
                    &t.username
                };
                println!("Lumio: logged in as {}", user);
                println!("  API: {}", t.base_url);
                println!(
                    "  Token: {}...{}",
                    &t.token[..8.min(t.token.len())],
                    &t.token[t.token.len().saturating_sub(4)..]
                );
            }
            None => {
                println!("Lumio: not logged in");
                println!("  Run `hermes lumio` to login.");
            }
        },
        Some(other) => {
            println!(
                "Unknown lumio action: '{}'. Use: login, logout, status.",
                other
            );
        }
    }
    Ok(())
}

/// Handle `hermes setup`.
/// Read a secret without echoing it. On a terminal only the echo is turned
/// off, so the line discipline still handles Backspace and Ctrl+C; piped input
/// is read as a plain line.
fn read_masked_line(prompt: &str) -> String {
    use std::io::{BufRead, IsTerminal, Write};

    print!("{prompt}");
    std::io::stdout().flush().ok();
    let mut original: libc::termios = unsafe { std::mem::zeroed() };
    let terminal = std::io::stdin().is_terminal()
        && unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut original) } == 0;
    if terminal {
        let mut hidden = original;
        hidden.c_lflag &= !libc::ECHO;
        unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &hidden) };
    }
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).ok();
    if terminal {
        unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &original) };
        println!();
    }
    line.trim().to_string()
}

async fn run_setup() -> Result<(), AgentError> {
    use std::io::{self, BufRead, Write};

    println!("Hermes Agent — Setup Wizard");
    println!("===========================\n");

    let config_dir = hermes_config::hermes_home();
    println!("Config directory: {}", config_dir.display());

    // 1. Create directory structure
    let subdirs = ["profiles", "sessions", "logs", "skills"];
    for dir in [config_dir.clone()]
        .into_iter()
        .chain(subdirs.iter().map(|d| config_dir.join(d)))
    {
        if dir.exists() {
            println!("  ✓ {} exists", dir.display());
        } else {
            std::fs::create_dir_all(&dir).map_err(|e| {
                AgentError::Io(format!("Failed to create {}: {}", dir.display(), e))
            })?;
            println!("  ✓ Created {}", dir.display());
        }
    }

    let config_path = config_dir.join("config.yaml");

    // 2. Prompt for API key (masked; the stdin lock must come after it)
    let api_key = read_masked_line("\nOpenAI API key (leave blank to skip): ");
    let stdin = io::stdin();
    let mut reader = stdin.lock();

    // 3. Prompt for model
    println!("\nAvailable models:");
    println!("  1) openai:gpt-4o          (recommended)");
    println!("  2) openai:gpt-4o-mini     (fast & cheap)");
    println!("  3) anthropic:claude-3-5-sonnet");
    println!("  4) openrouter:auto        (multi-provider)");
    print!("Choose model [1]: ");
    io::stdout().flush().ok();
    let mut model_choice = String::new();
    reader.read_line(&mut model_choice).ok();
    let model = match model_choice.trim() {
        "2" => "openai:gpt-4o-mini",
        "3" => "anthropic:claude-3-5-sonnet",
        "4" => "openrouter:auto",
        _ => "openai:gpt-4o",
    };

    // 4. Prompt for personality
    print!("\nPersonality (default, concise, creative, technical) [default]: ");
    io::stdout().flush().ok();
    let mut personality = String::new();
    reader.read_line(&mut personality).ok();
    let personality = personality.trim();
    let personality = if personality.is_empty() {
        "default"
    } else {
        personality
    };

    // 5. Write config.yaml
    if config_path.exists() {
        print!("\nconfig.yaml already exists. Overwrite? [y/N]: ");
        io::stdout().flush().ok();
        let mut answer = String::new();
        reader.read_line(&mut answer).ok();
        if !answer.trim().eq_ignore_ascii_case("y") {
            println!("Keeping existing config.yaml.");
            println!("\nSetup complete! Run `hermes` to start an interactive session.");
            return Ok(());
        }
    }

    let mut config_content = String::from("# Hermes Agent Configuration\n\n");
    config_content.push_str(&format!("model: {}\n", model));
    config_content.push_str(&format!("personality: {}\n\n", personality));

    if !api_key.is_empty() {
        config_content.push_str("llm_providers:\n");
        config_content.push_str("  openai:\n");
        config_content.push_str(&format!("    api_key: {}\n", api_key));
    }

    hermes_config::write_secret_file(&config_path, &config_content)
        .map_err(|e| AgentError::Io(format!("Failed to write config: {}", e)))?;
    println!("\n  ✓ Wrote config.yaml");

    // 6. Write default profile
    let default_profile = config_dir.join("profiles").join("default.yaml");
    if !default_profile.exists() {
        let profile_content = format!(
            "# Default Hermes Profile\nname: default\nmodel: {}\npersonality: {}\n",
            model, personality,
        );
        std::fs::write(&default_profile, profile_content)
            .map_err(|e| AgentError::Io(format!("Failed to write profile: {}", e)))?;
        println!("  ✓ Created default profile");
    }

    println!("\nSetup complete! Run `hermes` to start an interactive session.");
    println!("Run `hermes doctor` to check system requirements.");
    Ok(())
}

/// Handle `hermes doctor`.
async fn run_doctor(cli: Cli) -> Result<(), AgentError> {
    println!("Hermes Agent — System Check");
    println!("===========================\n");

    // Check config
    let config_dir = hermes_config::hermes_home();
    print!("Config directory ({})... ", config_dir.display());
    if config_dir.exists() {
        println!("✓");
    } else {
        println!("✗ (run `hermes setup`)");
    }

    // Check config.yaml
    let config_path = config_dir.join("config.yaml");
    print!("config.yaml... ");
    if config_path.exists() {
        println!("✓");
    } else {
        println!("✗ (run `hermes setup`)");
    }

    // Check API keys via environment
    let api_checks = [
        ("OPENAI_API_KEY", "OpenAI"),
        ("ANTHROPIC_API_KEY", "Anthropic"),
        ("OPENROUTER_API_KEY", "OpenRouter"),
        ("EXA_API_KEY", "Exa (web search)"),
        ("FIRECRAWL_API_KEY", "Firecrawl (web extract)"),
    ];

    println!("\nAPI Keys:");
    for (env_var, name) in &api_checks {
        print!("  {} ({})... ", name, env_var);
        if std::env::var(env_var).is_ok() {
            println!("✓");
        } else {
            println!("✗ (not set)");
        }
    }

    // Check external tools
    println!("\nExternal tools:");
    let tool_checks = [("docker", "Docker"), ("ssh", "SSH"), ("git", "Git")];

    for (cmd, name) in &tool_checks {
        print!("  {}... ", name);
        match tokio::process::Command::new("which")
            .arg(cmd)
            .output()
            .await
        {
            Ok(output) if output.status.success() => println!("✓"),
            _ => println!("✗ (not found)"),
        }
    }

    // Try loading config
    println!("\nConfiguration:");
    print!("  Loading config... ");
    match load_config(cli.config_dir.as_deref()) {
        Ok(config) => {
            println!("✓");
            println!(
                "  Model: {}",
                config.model.as_deref().unwrap_or("(default)")
            );
            println!(
                "  Max turns: {}",
                hermes_config::config::turn_limit_label(config.max_turns)
            );
            let platform_count = config.platforms.iter().filter(|(_, p)| p.enabled).count();
            println!("  Enabled platforms: {}", platform_count);
        }
        Err(e) => {
            println!("✗ ({})", e);
        }
    }

    println!("\nDone.");
    Ok(())
}

/// Handle `hermes update`.
async fn run_update() -> Result<(), AgentError> {
    println!("Hermes Agent v{}", env!("CARGO_PKG_VERSION"));
    println!("{}", hermes_cli::update::check_for_updates().await?);
    Ok(())
}

/// Handle `hermes status`.
async fn run_status(cli: Cli) -> Result<(), AgentError> {
    println!("Hermes Agent — Status");
    println!("=====================\n");

    println!("Version: {}", env!("CARGO_PKG_VERSION"));
    println!(
        "Python baseline: v2026.4.16 ({})",
        "1dd6b5d5fb94cac59e93388f9aeee6bc365b8f42"
    );

    let config =
        load_config(cli.config_dir.as_deref()).map_err(|e| AgentError::Config(e.to_string()))?;

    println!(
        "Model:   {}",
        config.model.as_deref().unwrap_or("(default: gpt-4o)")
    );
    println!(
        "Personality: {}",
        config.personality.as_deref().unwrap_or("(none)")
    );
    println!(
        "Max turns: {}",
        hermes_config::config::turn_limit_label(config.max_turns)
    );

    let enabled_platforms: Vec<&String> = config
        .platforms
        .iter()
        .filter(|(_, pc)| pc.enabled)
        .map(|(name, _)| name)
        .collect();
    if enabled_platforms.is_empty() {
        println!("Platforms: (none enabled)");
    } else {
        println!(
            "Platforms: {}",
            enabled_platforms
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    let config_dir = hermes_config::hermes_home();
    println!("\nConfig dir: {}", config_dir.display());

    println!(
        "Nous managed tools: {}",
        if hermes_config::managed_nous_tools_enabled() {
            "available"
        } else {
            "unavailable"
        }
    );

    println!("\nTool capability backends:");
    let web_ready = hermes_config::is_managed_tool_gateway_ready(
        "firecrawl",
        hermes_config::ResolveOptions::default(),
    );
    let image_ready = hermes_config::is_managed_tool_gateway_ready(
        "fal-queue",
        hermes_config::ResolveOptions::default(),
    );
    let tts_ready = hermes_config::is_managed_tool_gateway_ready(
        "openai-audio",
        hermes_config::ResolveOptions::default(),
    );
    let browser_ready = hermes_config::is_managed_tool_gateway_ready(
        "browser-use",
        hermes_config::ResolveOptions::default(),
    );
    println!(
        "  web:       use_gateway={} managed_ready={}",
        config.web.use_gateway, web_ready
    );
    println!(
        "  image_gen: use_gateway={} managed_ready={}",
        config.image_gen.use_gateway, image_ready
    );
    println!(
        "  tts:       use_gateway={} managed_ready={}",
        config.tts.use_gateway, tts_ready
    );
    println!(
        "  browser:   use_gateway={} managed_ready={} cloud_provider={}",
        config.browser.use_gateway,
        browser_ready,
        config.browser.cloud_provider.as_deref().unwrap_or("auto")
    );

    println!("\nExecution backend:");
    println!("  terminal.backend={:?}", config.terminal.backend);
    if matches!(
        config.terminal.backend,
        hermes_config::TerminalBackendType::Modal
    ) {
        let direct_modal = std::env::var("MODAL_API_TOKEN")
            .ok()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        let modal_state = hermes_config::resolve_modal_backend_state(
            config.terminal.modal_mode.as_deref(),
            direct_modal,
            hermes_config::is_managed_tool_gateway_ready(
                "modal",
                hermes_config::ResolveOptions::default(),
            ),
        );
        println!(
            "  modal_mode={} selected={}",
            modal_state.mode.as_str(),
            modal_state
                .selected_backend
                .map(|s| s.as_str())
                .unwrap_or("none")
        );
    }

    // Check for active sessions
    let sessions_dir = config_dir.join("sessions");
    if sessions_dir.exists() {
        let count = std::fs::read_dir(&sessions_dir)
            .map(|entries| entries.filter_map(|e| e.ok()).count())
            .unwrap_or(0);
        println!("Saved sessions: {}", count);
    }

    // Check for profiles
    let profiles_dir = config_dir.join("profiles");
    if profiles_dir.exists() {
        let profiles: Vec<String> = std::fs::read_dir(&profiles_dir)
            .map(|entries| {
                entries
                    .filter_map(|e| e.ok())
                    .filter(|e| {
                        e.path()
                            .extension()
                            .map(|ext| ext == "yaml" || ext == "yml")
                            .unwrap_or(false)
                    })
                    .filter_map(|e| {
                        e.path()
                            .file_stem()
                            .map(|s| s.to_string_lossy().into_owned())
                    })
                    .collect()
            })
            .unwrap_or_default();
        if profiles.is_empty() {
            println!("Profiles: (none)");
        } else {
            println!("Profiles: {}", profiles.join(", "));
        }
    }

    Ok(())
}

/// Handle `hermes logs`.
async fn run_logs(cli: Cli, lines: u32, follow: bool) -> Result<(), AgentError> {
    let log_file = log_file_path(&cli);

    if !log_file.exists() {
        println!("No log file found at: {}", log_file.display());
        println!("Logs are written here during interactive sessions.");
        return Ok(());
    }

    if follow {
        println!("Tailing {}... (Ctrl+C to stop)\n", log_file.display());
        // `-F` follows the name: after a rotation it moves to the new file.
        let mut child = tokio::process::Command::new("tail")
            .args(["-F", "-n", &lines.to_string()])
            .arg(&log_file)
            .spawn()
            .map_err(|e| AgentError::Io(format!("Failed to tail log file: {}", e)))?;

        tokio::select! {
            status = child.wait() => {
                match status {
                    Ok(s) if !s.success() => {
                        eprintln!("tail exited with status: {}", s);
                    }
                    Err(e) => {
                        eprintln!("Error waiting for tail: {}", e);
                    }
                    _ => {}
                }
            }
            _ = tokio::signal::ctrl_c() => {
                child.kill().await.ok();
                println!("\nStopped tailing logs.");
            }
        }
    } else {
        let content = std::fs::read_to_string(&log_file)
            .map_err(|e| AgentError::Io(format!("Failed to read log file: {}", e)))?;
        let all_lines: Vec<&str> = content.lines().collect();
        let start = all_lines.len().saturating_sub(lines as usize);
        for line in &all_lines[start..] {
            println!("{}", line);
        }
        println!(
            "\n(Showing last {} of {} lines from {})",
            all_lines.len() - start,
            all_lines.len(),
            log_file.display()
        );
    }
    Ok(())
}

/// Handle `hermes profile [action] [name]`.
async fn run_profile(
    cli: Cli,
    action: Option<String>,
    name: Option<String>,
) -> Result<(), AgentError> {
    let config_dir = cli
        .config_dir
        .as_deref()
        .map(std::path::PathBuf::from)
        .unwrap_or_else(hermes_config::hermes_home);
    let profiles_dir = config_dir.join("profiles");

    match action.as_deref() {
        None => {
            // Show current profile
            let config = load_config(cli.config_dir.as_deref())
                .map_err(|e| AgentError::Config(e.to_string()))?;
            println!("Current profile:");
            println!(
                "  Model:       {}",
                config.model.as_deref().unwrap_or("gpt-4o")
            );
            println!(
                "  Personality: {}",
                config.personality.as_deref().unwrap_or("default")
            );
            println!(
                "  Max turns:   {}",
                hermes_config::config::turn_limit_label(config.max_turns)
            );
            println!("\nUse `hermes profile list` to see all profiles.");
        }
        Some("list") => {
            if !profiles_dir.exists() {
                println!("No profiles directory found. Run `hermes setup` first.");
                return Ok(());
            }
            let entries: Vec<String> = std::fs::read_dir(&profiles_dir)
                .map(|rd| {
                    rd.filter_map(|e| e.ok())
                        .filter(|e| {
                            e.path()
                                .extension()
                                .map(|ext| ext == "yaml" || ext == "yml")
                                .unwrap_or(false)
                        })
                        .filter_map(|e| {
                            e.path()
                                .file_stem()
                                .map(|s| s.to_string_lossy().into_owned())
                        })
                        .collect()
                })
                .unwrap_or_default();

            if entries.is_empty() {
                println!("No profiles found. Create one with `hermes profile create <name>`.");
            } else {
                println!("Available profiles:");
                for name in &entries {
                    println!("  • {}", name);
                }
            }
        }
        Some("create") => {
            let name = name.ok_or_else(|| {
                AgentError::Config(
                    "Missing profile name. Usage: hermes profile create <name>".into(),
                )
            })?;

            std::fs::create_dir_all(&profiles_dir)
                .map_err(|e| AgentError::Io(format!("Failed to create profiles dir: {}", e)))?;

            let profile_path = profiles_dir.join(format!("{}.yaml", name));
            if profile_path.exists() {
                println!(
                    "Profile '{}' already exists at {}",
                    name,
                    profile_path.display()
                );
                return Ok(());
            }

            let content = format!(
                "# Hermes Profile: {}\nname: {}\nmodel: openai:gpt-4o\npersonality: default\n",
                name, name
            );
            std::fs::write(&profile_path, content)
                .map_err(|e| AgentError::Io(format!("Failed to write profile: {}", e)))?;
            println!("Created profile '{}' at {}", name, profile_path.display());
            println!(
                "Edit it to customize, then switch with `hermes profile switch {}`.",
                name
            );
        }
        Some("switch") => {
            let name = name.ok_or_else(|| {
                AgentError::Config(
                    "Missing profile name. Usage: hermes profile switch <name>".into(),
                )
            })?;

            let profile_path = profiles_dir.join(format!("{}.yaml", name));
            if !profile_path.exists() {
                // Also try .yml
                let alt = profiles_dir.join(format!("{}.yml", name));
                if !alt.exists() {
                    println!("Profile '{}' not found. Available profiles:", name);
                    if let Ok(rd) = std::fs::read_dir(&profiles_dir) {
                        for entry in rd.filter_map(|e| e.ok()) {
                            if let Some(stem) = entry.path().file_stem() {
                                println!("  • {}", stem.to_string_lossy());
                            }
                        }
                    }
                    return Ok(());
                }
            }
            println!("Switched to profile: {}", name);
            println!("(Profile loading will be applied on next `hermes` session)");
        }
        Some(other) => {
            println!(
                "Unknown profile action: '{}'. Use 'list', 'create', or 'switch'.",
                other
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermes_config::session::SessionConfig;
    use hermes_config::PlatformConfig;
    use hermes_gateway::dm::DmManager;
    use hermes_gateway::{Gateway, SessionManager};

    fn gateway_cli(args: &[&str], config_dir: &Path) -> Cli {
        let mut argv: Vec<std::ffi::OsString> = ["hermes", "gateway", "start"]
            .iter()
            .chain(args)
            .map(Into::into)
            .collect();
        argv.push("-C".into());
        argv.push(config_dir.into());
        Cli::parse_from(Cli::normalize_args(argv))
    }

    #[test]
    fn refusals_go_to_the_home_unless_a_full_path_is_set() {
        let home = Path::new("/srv/bot-home");
        let in_home = home.join("failed-guards");

        assert_eq!(refusal_record_dir(None, home), in_home);
        assert_eq!(refusal_record_dir(Some("".into()), home), in_home);
        // Nothing expands `~` here: taken as is, it makes a `~` folder in the current one.
        assert_eq!(refusal_record_dir(Some("~/records".into()), home), in_home);
        assert_eq!(
            refusal_record_dir(Some("/srv/records".into()), home),
            Path::new("/srv/records")
        );
    }

    #[test]
    fn gateway_takes_the_model_of_the_m_flag() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.yaml"), "model: openai:gpt-4o\n").unwrap();

        let with_flag = gateway_cli(&["-m", "ollama:qwen:latest"], home.path());
        assert_eq!(with_flag.model.as_deref(), Some("ollama:qwen:latest"));
        let config = load_gateway_config(&with_flag).unwrap();
        assert_eq!(config.model.as_deref(), Some("ollama:qwen:latest"));
        // the flag is accepted before the action as well
        let before = Cli::parse_from(Cli::normalize_args([
            "hermes",
            "-m",
            "ollama:qwen:latest",
            "gateway",
        ]));
        assert_eq!(before.model.as_deref(), Some("ollama:qwen:latest"));

        // without the flag the loaded config stays as it is
        let without_flag = gateway_cli(&[], home.path());
        let loaded = load_config(without_flag.config_dir.as_deref()).unwrap();
        assert_eq!(
            load_gateway_config(&without_flag).unwrap().model,
            loaded.model
        );
    }

    fn make_platform(enabled: bool, token: Option<&str>) -> PlatformConfig {
        let mut cfg = PlatformConfig {
            enabled,
            ..Default::default()
        };
        if let Some(t) = token {
            cfg.token = Some(t.to_string());
        }
        cfg
    }

    fn make_gateway() -> Arc<Gateway> {
        Arc::new(Gateway::new(
            Arc::new(SessionManager::new(SessionConfig::default())),
            DmManager::with_pair_behavior(),
            hermes_gateway::gateway::GatewayConfig::default(),
        ))
    }

    #[test]
    fn python_hermes_home_is_marked_by_state_db_in_it_or_above_profiles() {
        let root = tempfile::tempdir().unwrap();
        // A Python home: `state.db` in the home itself.
        let python_home = root.path().join("python");
        std::fs::create_dir_all(python_home.join("profiles/work")).unwrap();
        std::fs::write(python_home.join("state.db"), b"").unwrap();
        assert!(is_python_hermes_home(&python_home));
        // A profile folder of that home has no `state.db` yet: the folder above `profiles` marks it.
        assert!(is_python_hermes_home(&python_home.join("profiles/work")));
        // A folder named `.hermes` without the marker is a fresh hermes-rs home.
        let rs_home = root.path().join(".hermes");
        std::fs::create_dir_all(rs_home.join("profiles/work")).unwrap();
        std::fs::write(rs_home.join("sessions.db"), b"").unwrap();
        assert!(!is_python_hermes_home(&rs_home));
        assert!(!is_python_hermes_home(&rs_home.join("profiles/work")));
        // A folder named `state.db` is not the marker file.
        let fake = root.path().join("fake");
        std::fs::create_dir_all(fake.join("state.db")).unwrap();
        assert!(!is_python_hermes_home(&fake));
    }

    #[test]
    fn python_hermes_home_looks_only_in_the_home_and_above_a_profiles_folder() {
        let root = tempfile::tempdir().unwrap();
        // A `state.db` of another program two levels above a home that is not under
        // `profiles` must not turn the skill off.
        std::fs::write(root.path().join("state.db"), b"").unwrap();
        let home = root.path().join("a/b");
        std::fs::create_dir_all(&home).unwrap();
        assert!(!is_python_hermes_home(&home));
        // The parent of the home is not checked either, unless it is named `profiles`.
        let other = root.path().join("other");
        std::fs::create_dir_all(other.join("work")).unwrap();
        std::fs::write(other.join("state.db"), b"").unwrap();
        assert!(!is_python_hermes_home(&other.join("work")));
        // A profile home two levels below the Python home keeps working.
        let python_home = root.path().join("python");
        std::fs::create_dir_all(python_home.join("profiles/x")).unwrap();
        std::fs::write(python_home.join("state.db"), b"").unwrap();
        assert!(is_python_hermes_home(&python_home.join("profiles/x")));
        // A folder named `profiles` that has no Python home above it is no marker.
        let lone = root.path().join("lone");
        std::fs::create_dir_all(lone.join("profiles/x")).unwrap();
        assert!(!is_python_hermes_home(&lone.join("profiles/x")));
    }

    fn runs_agent(args: &[&str]) -> bool {
        let args = std::iter::once("hermes").chain(args.iter().copied());
        let cli = Cli::parse_from(Cli::normalize_args(args));
        command_runs_agent(&cli.effective_command())
    }

    #[test]
    fn only_bare_gateway_gateway_start_and_serve_start_run_an_agent() {
        assert!(runs_agent(&[]));
        assert!(runs_agent(&["gateway"]));
        assert!(runs_agent(&["gateway", "start"]));
        for action in ["status", "stop", "setup"] {
            assert!(!runs_agent(&["gateway", action]), "gateway {action}");
        }
        assert!(runs_agent(&["serve"]));
        assert!(runs_agent(&["serve", "start"]));
        assert!(runs_agent(&["serve", "--port", "9090"]));
        for action in ["status", "stop"] {
            assert!(!runs_agent(&["serve", action]), "serve {action}");
        }
        assert!(!runs_agent(&["send", "--to", "telegram:1", "hi"]));
    }

    #[test]
    fn auth_provider_aliases_cover_primary_chains() {
        assert_eq!(normalize_auth_provider("tg"), "telegram");
        assert_eq!(normalize_auth_provider("wechat"), "weixin");
        assert_eq!(normalize_auth_provider("wx"), "weixin");
        assert_eq!(normalize_auth_provider("api-server"), "api_server");
        assert_eq!(normalize_auth_provider("mm"), "mattermost");
    }

    #[test]
    fn native_mode_follows_reference_precedence() {
        // HERMES_TUI_NATIVE wins; a falsy HERMES_TUI_INLINE gives the full-screen mode;
        // everything else is the inline mode (the terminal selects text).
        assert_eq!(native_mode(Some("1"), None, false), TuiMode::Native);
        assert_eq!(native_mode(Some("1"), Some("0"), false), TuiMode::Native);
        assert_eq!(native_mode(None, Some("yes"), false), TuiMode::Inline);
        assert_eq!(native_mode(None, Some("0"), true), TuiMode::Fullscreen);
        assert_eq!(native_mode(None, Some("false"), false), TuiMode::Fullscreen);
        assert_eq!(native_mode(None, None, true), TuiMode::Inline);
        assert_eq!(native_mode(None, None, false), TuiMode::Inline);
        assert_eq!(native_mode(None, Some("junk"), false), TuiMode::Inline);
        // A falsy NATIVE does not block a truthy INLINE.
        assert_eq!(native_mode(Some("0"), Some("on"), false), TuiMode::Inline);
    }

    #[test]
    fn termux_mode_defaults_on_in_termux_and_honours_the_override() {
        assert!(!termux_mode(false, None));
        assert!(!termux_mode(false, Some("1")));
        assert!(termux_mode(true, None));
        assert!(termux_mode(true, Some("")));
        assert!(termux_mode(true, Some("on")));
        assert!(!termux_mode(true, Some("0")));
    }

    #[test]
    fn gateway_auth_provider_keys_include_primary_platforms() {
        for key in ["telegram", "weixin", "discord", "slack"] {
            let mapped = gateway_platform_provider_key(key);
            if key == "telegram" || key == "weixin" {
                assert!(mapped.is_none(), "{key} handled by dedicated auth flow");
            } else {
                assert_eq!(mapped, Some(key));
            }
        }
    }

    #[test]
    fn gateway_requirement_check_flags_missing_required_fields() {
        let mut config = hermes_config::GatewayConfig::default();
        config
            .platforms
            .insert("telegram".to_string(), make_platform(true, None));
        config
            .platforms
            .insert("qqbot".to_string(), make_platform(true, None));
        let issues = hermes_gateway::gateway_requirement_issues(&config);
        assert!(issues.iter().any(|s| s.contains("telegram")));
        assert!(issues.iter().any(|s| s.contains("qqbot")));
    }

    #[test]
    fn gateway_requirement_check_accepts_complete_qqbot_and_wecom_callback() {
        let mut config = hermes_config::GatewayConfig::default();

        let mut qqbot = make_platform(true, None);
        qqbot
            .extra
            .insert("app_id".to_string(), serde_json::json!("qq-app"));
        qqbot
            .extra
            .insert("client_secret".to_string(), serde_json::json!("qq-secret"));
        config.platforms.insert("qqbot".to_string(), qqbot);

        let mut wecom_cb = make_platform(true, Some("cb-token"));
        wecom_cb
            .extra
            .insert("corp_id".to_string(), serde_json::json!("wwcorp"));
        wecom_cb
            .extra
            .insert("corp_secret".to_string(), serde_json::json!("corp-secret"));
        wecom_cb
            .extra
            .insert("agent_id".to_string(), serde_json::json!("1000002"));
        wecom_cb.extra.insert(
            "encoding_aes_key".to_string(),
            serde_json::json!("abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG"),
        );
        config
            .platforms
            .insert("wecom_callback".to_string(), wecom_cb);

        assert!(hermes_gateway::gateway_requirement_issues(&config).is_empty());
    }

    #[tokio::test]
    async fn register_gateway_adapters_registers_primary_platforms_when_config_is_complete() {
        // The lock file of the bot must not land in the real state folder.
        let state = tempfile::tempdir().unwrap();
        std::env::set_var("XDG_STATE_HOME", state.path());
        let mut config = hermes_config::GatewayConfig::default();

        let mut telegram = make_platform(true, Some("tg-token"));
        telegram
            .extra
            .insert("polling".to_string(), serde_json::json!(false));
        config.platforms.insert("telegram".to_string(), telegram);

        let mut weixin = make_platform(true, Some("wx-token"));
        weixin
            .extra
            .insert("account_id".to_string(), serde_json::json!("wxid_abc"));
        config.platforms.insert("weixin".to_string(), weixin);

        config.platforms.insert(
            "discord".to_string(),
            make_platform(true, Some("discord-token")),
        );
        config
            .platforms
            .insert("slack".to_string(), make_platform(true, Some("xoxb-slack")));

        let gateway = make_gateway();
        let mut sidecar_tasks = Vec::new();
        register_gateway_adapters(&config, gateway.clone(), &mut sidecar_tasks)
            .await
            .expect("primary platform registration should succeed");

        let mut names = gateway.adapter_names().await;
        names.sort();
        assert!(names.contains(&"telegram".to_string()));
        assert!(names.contains(&"weixin".to_string()));
        assert!(names.contains(&"discord".to_string()));
        assert!(names.contains(&"slack".to_string()));

        for task in sidecar_tasks {
            task.abort();
        }
    }

    #[tokio::test]
    async fn register_gateway_adapters_skips_primary_platforms_when_required_credentials_missing() {
        let mut config = hermes_config::GatewayConfig::default();
        config
            .platforms
            .insert("telegram".to_string(), make_platform(true, None));
        config
            .platforms
            .insert("weixin".to_string(), make_platform(true, None));
        config
            .platforms
            .insert("discord".to_string(), make_platform(true, None));
        config
            .platforms
            .insert("slack".to_string(), make_platform(true, None));

        let gateway = make_gateway();
        let mut sidecar_tasks = Vec::new();
        register_gateway_adapters(&config, gateway.clone(), &mut sidecar_tasks)
            .await
            .expect("missing credentials should be handled gracefully");

        assert!(
            gateway.adapter_names().await.is_empty(),
            "no primary adapter should register when required credentials are missing"
        );
        for task in sidecar_tasks {
            task.abort();
        }
    }

    #[tokio::test]
    async fn register_gateway_adapters_registers_qqbot_and_wecom_callback() {
        let mut config = hermes_config::GatewayConfig::default();

        let mut qqbot = make_platform(true, None);
        qqbot
            .extra
            .insert("app_id".to_string(), serde_json::json!("qq-app"));
        qqbot
            .extra
            .insert("client_secret".to_string(), serde_json::json!("qq-secret"));
        config.platforms.insert("qqbot".to_string(), qqbot);

        let mut wecom_cb = make_platform(true, None);
        wecom_cb
            .extra
            .insert("corp_id".to_string(), serde_json::json!("wwcorp"));
        wecom_cb
            .extra
            .insert("corp_secret".to_string(), serde_json::json!("corp-secret"));
        wecom_cb
            .extra
            .insert("agent_id".to_string(), serde_json::json!("1000002"));
        wecom_cb
            .extra
            .insert("token".to_string(), serde_json::json!("cb-token"));
        wecom_cb.extra.insert(
            "encoding_aes_key".to_string(),
            serde_json::json!("abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG"),
        );
        config
            .platforms
            .insert("wecom_callback".to_string(), wecom_cb);

        let gateway = make_gateway();
        let mut sidecar_tasks = Vec::new();
        register_gateway_adapters(&config, gateway.clone(), &mut sidecar_tasks)
            .await
            .expect("qqbot and wecom_callback should register");

        let names = gateway.adapter_names().await;
        assert!(names.contains(&"qqbot".to_string()));
        assert!(names.contains(&"wecom_callback".to_string()));
    }
}
