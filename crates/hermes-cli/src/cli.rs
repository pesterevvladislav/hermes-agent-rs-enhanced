//! CLI argument parsing.
//!
//! Defines the command-line interface for the hermes binary.
//!
//! ## Command tree (v0.2)
//!
//! ```text
//! hermes                          # interactive REPL (default)
//! hermes chat                     # single-shot query
//! hermes serve                    # API server + gateway + cron
//! hermes cloud                    # cloud task workflows (list/exec/status)
//! hermes gateway                  # platform gateway only (no API)
//! hermes config                   # configuration management
//! hermes model                    # model / provider management
//! hermes auth                     # authentication (login/logout/status)
//! hermes tools                    # tool management
//! hermes mcp                      # MCP server management
//! hermes skills                   # skill management
//! hermes plugins                  # plugin management
//! hermes sessions                 # session management (incl. export/dump)
//! hermes memory                   # memory provider management (incl. setup)
//! hermes cron                     # cron job management
//! hermes acp                      # Agent Communication Protocol
//! hermes setup                    # interactive setup wizard
//! hermes doctor                   # dependency & config health check
//! hermes status                   # running status
//! hermes logs                     # recent logs
//! hermes profile                  # profile management
//! hermes backup / import          # backup & restore
//! hermes update / version         # update & version info
//! hermes completion               # shell completions
//! hermes uninstall                # uninstall helper
//! hermes send                     # send a Telegram message (--to telegram:CHAT[:THREAD])
//! ```

use clap::{Parser, Subcommand};

// ---------------------------------------------------------------------------
// CliCommand
// ---------------------------------------------------------------------------

/// Top-level subcommands for the hermes CLI.
#[derive(Debug, Clone, Subcommand)]
pub enum CliCommand {
    // ── Core ────────────────────────────────────────────────────────
    /// Start an interactive session (default when no subcommand is given).
    #[command(name = "hermes")]
    Hermes,

    /// Start an interactive chat session.
    Chat {
        /// Single-shot query (non-interactive).
        #[arg(short, long)]
        query: Option<String>,
        /// Preload a skill before chatting.
        #[arg(long)]
        preload_skill: Option<String>,
        /// Skip confirmation for dangerous tools.
        #[arg(long)]
        yolo: bool,
        /// Run one turn of the chat of `--resume=ID` for the messages that wait in its
        /// Telegram topic. The bot starts this for a chat whose terminal is closed.
        #[arg(long, hide = true, conflicts_with = "query")]
        from_topic: bool,
    },

    /// Start or manage unified runtime (API server + gateway + cron).
    ///
    /// Examples:
    ///   hermes serve                    — start all subsystems
    ///   hermes serve --no-gateway       — API + cron only
    ///   hermes serve --no-cron          — API + gateway only
    ///   hermes serve stop               — stop the running server
    Serve {
        /// Action: "start", "stop", or "status" (defaults to "start").
        action: Option<String>,
        /// Host for API server bind address. Any host but loopback needs HERMES_HTTP_API_KEY.
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        /// Port for API server bind address.
        #[arg(long, default_value = "3000")]
        port: u16,
        /// Disable gateway (platform adapters) subsystem.
        #[arg(long)]
        no_gateway: bool,
        /// Disable cron subsystem.
        #[arg(long)]
        no_cron: bool,
    },

    /// Interact with cloud tasks from the terminal.
    ///
    /// Examples:
    ///   hermes cloud login --email me@example.com    — store cloud bearer
    ///   hermes cloud whoami                          — show signed-in identity
    ///   hermes cloud logout                          — drop stored bearer
    ///   hermes cloud                                 — list recent cloud agents
    ///   hermes cloud list --limit 20                 — list recent cloud agents
    ///   hermes cloud exec --agent-id <id> "Fix lint errors"
    ///   hermes cloud status --agent-id <id>          — get cloud agent status
    ///   hermes cloud logs --agent-id <id>            — tail messages (Ctrl-C to stop)
    ///   hermes cloud logs --agent-id <id> --once     — print existing messages and exit
    Cloud {
        /// Action: "list", "exec", "status", "logs", "login", "logout", or
        /// "whoami" (defaults to "list").
        action: Option<String>,
        /// Target cloud agent id (required for status, optional for exec).
        #[arg(long)]
        agent_id: Option<String>,
        /// Prompt used with "exec".
        prompt: Option<String>,
        /// Target cloud environment id (parity placeholder).
        #[arg(long)]
        env: Option<String>,
        /// Best-of-N attempt count for cloud execution (1-4, parity placeholder).
        #[arg(long)]
        attempts: Option<u8>,
        /// Email used for `login` (will prompt if missing).
        #[arg(long)]
        email: Option<String>,
        /// Password used for `login` (will prompt if missing).
        #[arg(long)]
        password: Option<String>,
        /// Override base URL for `login`. Defaults to HERMES_CLOUD_API_URL or
        /// the URL stored from a previous login.
        #[arg(long = "url")]
        url_override: Option<String>,
        /// Treat `login` request as a registration (POST /api/v1/auth/register).
        #[arg(long)]
        register: bool,
        /// For `logs`: print existing messages once and exit (no follow).
        #[arg(long)]
        once: bool,
        /// For `logs`: poll interval in seconds (defaults to 2).
        #[arg(long = "interval", default_value_t = 2)]
        poll_interval_secs: u64,
        /// Max rows for "list".
        #[arg(long, default_value_t = 20)]
        limit: u32,
        /// Print raw JSON output.
        #[arg(long)]
        json: bool,
    },

    /// Start or manage the platform gateway (no API server).
    ///
    /// Examples:
    ///   hermes gateway start            — start the gateway
    ///   hermes gateway status           — check gateway status
    ///   hermes gateway restart --detach — replace the running gateway when its work is done
    ///   hermes gateway setup            — interactive platform setup
    ///   hermes gateway setup whatsapp   — WhatsApp-specific setup
    Gateway {
        /// Action: "start", "stop", "restart", "status", or "setup".
        action: Option<String>,
        /// Platform name for setup (e.g. "whatsapp", "telegram").
        #[arg(long)]
        platform: Option<String>,
        /// With "restart": a separate process waits until the gateway has no work, starts the
        /// new one and goes back to the previous binary when the new one does not start.
        #[arg(long)]
        detach: bool,
        /// With "restart --detach": the binary of the new gateway (default: this one).
        #[arg(long, value_name = "PATH")]
        binary: Option<std::path::PathBuf>,
        /// The separate process that "restart --detach" starts.
        #[arg(long, hide = true, conflicts_with = "detach")]
        deploy: bool,
    },

    // ── Configuration & Model ───────────────────────────────────────
    /// Configuration management.
    ///
    /// Examples:
    ///   hermes config                   — show full configuration
    ///   hermes config get model         — get a specific config key
    ///   hermes config set model gpt-4o  — set a config key
    ///   hermes config set region us-east-1 — set API region
    Config {
        /// Action: "get", "set", "show", "path", "edit", "check", "migrate".
        action: Option<String>,
        /// Configuration key.
        key: Option<String>,
        /// Configuration value (used with "set" action).
        value: Option<String>,
    },

    /// Model and provider management.
    ///
    /// Examples:
    ///   hermes model                    — show current model
    ///   hermes model openai:gpt-4o      — switch model
    ///   hermes model provider list      — list available providers
    ///   hermes model provider set openai — switch provider
    Model {
        /// Provider:model identifier, or sub-action ("provider").
        provider_model: Option<String>,
        /// Second positional for sub-actions (e.g. "list", "set").
        sub_action: Option<String>,
        /// Third positional for sub-action arguments.
        sub_arg: Option<String>,
    },

    /// Authentication management (login, logout, status).
    ///
    /// Examples:
    ///   hermes auth login               — login to default provider
    ///   hermes auth login lumio          — login to Lumio
    ///   hermes auth login anthropic      — authorize a Claude subscription
    ///   hermes auth login openai-codex   — authorize Codex with a device code
    ///   hermes auth login-key anthropic  — use an Anthropic API key
    ///   hermes auth import openrouter    — import an API key from the local auth.json
    ///   hermes auth logout openai       — logout from OpenAI
    ///   hermes auth status              — show auth status
    Auth {
        /// Action: login, login-key, import, logout, status.
        action: Option<String>,
        /// Provider: openai/anthropic/lumio/copilot/telegram/weixin.
        provider: Option<String>,
        /// For Weixin login: prefer QR flow.
        #[arg(long)]
        qr: bool,
        /// Model to use after login (for Lumio).
        #[arg(short, long)]
        model: Option<String>,
    },

    // ── Tools & Extensions ──────────────────────────────────────────
    /// List or manage available tools.
    Tools {
        /// Action: "list", "enable <name>", or "disable <name>".
        action: Option<String>,
        /// Tool or toolset of `enable` and `disable`.
        name: Option<String>,
    },

    /// MCP server management.
    Mcp {
        /// Action: serve/add/remove/list/test/configure.
        action: Option<String>,
        /// Server name or URL.
        #[arg(long)]
        server: Option<String>,
    },

    /// Skills management.
    Skills {
        /// Action: browse/search/install/inspect/list/check/update/audit/uninstall/publish/snapshot/tap/config.
        action: Option<String>,
        /// Skill name or search query.
        name: Option<String>,
        /// Additional argument (e.g. tap URL, snapshot path).
        #[arg(long)]
        extra: Option<String>,
    },

    /// Plugin management.
    Plugins {
        /// Action: install/update/remove/list/enable/disable.
        action: Option<String>,
        /// Plugin name.
        name: Option<String>,
        /// Git branch, tag, or commit to checkout after clone.
        #[arg(long = "ref")]
        git_ref: Option<String>,
        /// Allow clone from hosts outside the default allowlist.
        #[arg(long)]
        allow_untrusted_git_host: bool,
    },

    // ── Data & Sessions ─────────────────────────────────────────────
    /// Session management (list, export, delete, stats, dump).
    ///
    /// Examples:
    ///   hermes sessions                 — list sessions
    ///   hermes sessions export --id abc — export a session
    ///   hermes sessions stats           — usage analytics
    Sessions {
        /// Action: list/export/delete/prune/stats/rename/browse/dump.
        action: Option<String>,
        /// Session ID.
        #[arg(long)]
        id: Option<String>,
        /// New name (for rename) or output path (for export/dump).
        #[arg(long)]
        name: Option<String>,
        /// Output path (for export/dump).
        #[arg(long)]
        output: Option<String>,
    },

    /// Memory provider management.
    ///
    /// Examples:
    ///   hermes memory                   — show memory status
    ///   hermes memory setup             — run setup wizard
    ///   hermes memory setup redis       — configure redis
    ///   hermes memory off               — disable memory provider
    Memory {
        /// Action: setup/status/off.
        action: Option<String>,
        /// Provider name (e.g. "redis", "qdrant", "mem0").
        provider: Option<String>,
    },

    /// Cron job management.
    Cron {
        /// Action: list/create/delete/pause/resume/run/history.
        action: Option<String>,
        /// Job id.
        #[arg(long)]
        id: Option<String>,
        /// Cron schedule (create), e.g. "0 9 * * *".
        #[arg(long)]
        schedule: Option<String>,
        /// Prompt text (create).
        #[arg(long)]
        prompt: Option<String>,
    },

    /// ACP (Agent Communication Protocol) server.
    Acp {
        /// Action: start/status.
        action: Option<String>,
    },

    // ── System ──────────────────────────────────────────────────────
    /// Run the interactive setup wizard.
    Setup,

    /// Check dependencies and configuration health.
    Doctor,

    /// Show running status (active sessions, model, uptime).
    Status,

    /// Show recent logs.
    Logs {
        /// Number of recent log entries to show (default: 20).
        #[arg(default_value = "20")]
        lines: u32,
        /// Tail the log file in real-time.
        #[arg(short, long)]
        follow: bool,
    },

    /// Profile management (list, switch, create).
    Profile {
        /// Action: "list", "create", "switch", or omitted to show current.
        action: Option<String>,
        /// Profile name.
        name: Option<String>,
    },

    /// Backup configuration and sessions.
    Backup {
        /// Output path for backup archive.
        output: Option<String>,
        /// Put keys and tokens (.env, auth.json, auth/) into the archive too.
        #[arg(long)]
        secrets: bool,
    },

    /// Import configuration from backup.
    Import {
        /// Path to backup archive.
        path: String,
    },

    /// Check for updates.
    Update,

    /// Show version information.
    Version,

    /// Generate shell completion scripts.
    Completion {
        /// Shell type: bash/zsh/fish/powershell/elvish.
        shell: Option<String>,
    },

    /// Uninstall helper (removes ~/.hermes by default).
    Uninstall {
        /// Confirm destructive cleanup.
        #[arg(long)]
        yes: bool,
    },

    /// Send a text message to Telegram.
    ///
    /// Examples:
    ///   hermes-rs send --to telegram:123456789 "hello"
    ///   hermes-rs send -q --to telegram:-1001234567890:42 "hello topic"
    ///   echo "report" | hermes-rs send --to telegram:123456789
    ///   hermes-rs send --to telegram:123456789 --new-topic "Build" "started"
    Send {
        /// Target: `telegram:CHAT_ID[:THREAD_ID]` (THREAD_ID is a forum topic).
        #[arg(long)]
        to: String,

        /// Create a topic with this name in the private chat of `--to`, send the text there
        /// and print the address of the topic (also with `-q`).
        #[arg(long, value_name = "NAME")]
        new_topic: Option<String>,

        /// Print nothing on success (an error is still printed, exit code 1).
        #[arg(short = 'q', long)]
        quiet: bool,

        /// Message text; read from stdin when absent.
        text: Option<String>,
    },
}

// ---------------------------------------------------------------------------
// Cli
// ---------------------------------------------------------------------------

/// Hermes Agent CLI.
#[derive(Debug, Clone, Parser)]
#[command(
    name = "hermes",
    version,
    about = "Hermes Agent — autonomous AI agent with tool use",
    long_about = "Hermes Agent is an autonomous AI agent that can use tools, execute code, \
                  and interact with various platforms. Start an interactive session with `hermes` \
                  or use subcommands for specific tasks."
)]
pub struct Cli {
    /// The subcommand to execute. Defaults to starting an interactive session.
    #[command(subcommand)]
    pub command: Option<CliCommand>,

    /// Start the native terminal UI (also the default).
    #[arg(long)]
    pub tui: bool,

    /// Use the terminal's native scrollback for the TUI transcript.
    #[arg(long, visible_alias = "tui-native")]
    pub native: bool,

    /// Use the alternate screen with the built-in mouse selection
    /// (same as HERMES_TUI_INLINE=0).
    #[arg(long)]
    pub fullscreen: bool,

    /// Enable verbose / debug logging.
    #[arg(short = 'v', long, global = true)]
    pub verbose: bool,

    /// Override the configuration directory path.
    #[arg(short = 'C', long, global = true)]
    pub config_dir: Option<String>,

    /// Override the default model (e.g. "openai:gpt-4o").
    #[arg(short = 'm', long, global = true)]
    pub model: Option<String>,

    /// Override the personality / persona.
    #[arg(long, global = true)]
    pub personality: Option<String>,

    /// Use the profile `<home>/profiles/NAME`: its config, sessions and skills.
    #[arg(short = 'p', long, global = true, value_name = "NAME")]
    pub profile: Option<String>,

    /// Override the provider of the model (e.g. "openrouter").
    #[arg(long = "provider", global = true, value_name = "PROVIDER")]
    pub provider_override: Option<String>,

    /// Enable only these toolsets (comma-separated).
    #[arg(short = 't', long, global = true)]
    pub toolsets: Option<String>,

    /// Preload skills (repeat the flag or separate the names with commas).
    #[arg(short = 's', long, global = true, value_delimiter = ',')]
    pub skills: Vec<String>,

    /// Send one prompt, print only the answer and exit (for scripts). A
    /// dangerous command does not run unless the configuration allows it.
    #[arg(short = 'z', long, value_name = "PROMPT")]
    pub oneshot: Option<String>,

    /// Work in a new git worktree of this repository.
    #[arg(short = 'w', long, global = true)]
    pub worktree: bool,

    /// Resume a saved chat: an id, a unique id prefix or `latest` (the value
    /// when none is given). The value is attached with `=`; `main` rewrites
    /// `--resume ID` to that form (see [`Cli::normalize_args`]).
    #[arg(long, value_name = "ID", num_args = 0..=1, require_equals = true, default_missing_value = "latest")]
    pub resume: Option<String>,

    /// Resume the newest saved chat (same as `--resume latest`).
    #[arg(short = 'c', long = "continue")]
    pub continue_session: bool,
}

impl Cli {
    /// Return the effective command, defaulting to `CliCommand::Hermes`.
    pub fn effective_command(&self) -> CliCommand {
        match &self.oneshot {
            // `-z PROMPT` is `chat -q PROMPT`: same log file, same setup.
            Some(prompt) if self.command.is_none() => CliCommand::Chat {
                query: Some(prompt.clone()),
                preload_skill: None,
                yolo: false,
                from_topic: false,
            },
            _ => self.command.clone().unwrap_or(CliCommand::Hermes),
        }
    }

    /// The session to resume at start: `--resume [ID]` wins over `--continue`.
    pub fn resume_spec(&self) -> Option<String> {
        self.resume
            .clone()
            .or_else(|| self.continue_session.then(|| "latest".to_owned()))
    }

    /// Rewrite `--resume ID` to `--resume=ID`. `--resume` takes an optional
    /// value, and clap would otherwise let it swallow a subcommand name
    /// (`--resume serve`); a following flag or subcommand name stays as it is,
    /// so a bare `--resume` means `latest`. A session id equal to a subcommand
    /// name needs the `=` form.
    pub fn normalize_args<I>(args: I) -> Vec<std::ffi::OsString>
    where
        I: IntoIterator,
        I::Item: Into<std::ffi::OsString>,
    {
        use clap::CommandFactory;

        let command = Cli::command();
        let mut args = args.into_iter().map(Into::into).peekable();
        let mut out = Vec::new();
        while let Some(arg) = args.next() {
            if arg == "--" {
                out.push(arg);
                out.extend(args);
                break;
            }
            if arg == "--resume" {
                let value = args.peek().and_then(|next| next.to_str()).filter(|next| {
                    !next.starts_with('-')
                        && !command.get_subcommands().any(|sub| {
                            sub.get_name() == *next || sub.get_all_aliases().any(|a| a == *next)
                        })
                });
                if let Some(value) = value {
                    let mut joined = std::ffi::OsString::from("--resume=");
                    joined.push(value);
                    args.next();
                    out.push(joined);
                    continue;
                }
            }
            out.push(arg);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn parse_args(args: &[&str]) -> Cli {
        let argv = std::iter::once("hermes").chain(args.iter().copied());
        Cli::try_parse_from(Cli::normalize_args(argv)).unwrap()
    }

    #[test]
    fn resume_flag_forms_parse() {
        let resume = |args: &[&str]| parse_args(args).resume_spec();
        assert_eq!(resume(&[]), None);
        assert_eq!(resume(&["--resume"]).as_deref(), Some("latest"));
        assert_eq!(resume(&["--resume", "latest"]).as_deref(), Some("latest"));
        assert_eq!(
            resume(&["--resume", "1a2b3c4d"]).as_deref(),
            Some("1a2b3c4d")
        );
        assert_eq!(resume(&["--resume=1a2b3c4d"]).as_deref(), Some("1a2b3c4d"));
        assert_eq!(resume(&["--continue"]).as_deref(), Some("latest"));
        assert_eq!(resume(&["-c"]).as_deref(), Some("latest"));
        assert_eq!(resume(&["-c", "--tui"]).as_deref(), Some("latest"));
        assert_eq!(resume(&["--resume", "--tui"]).as_deref(), Some("latest"));
        // An explicit id wins over `--continue`.
        assert_eq!(resume(&["-c", "--resume", "abc"]).as_deref(), Some("abc"));
    }

    #[test]
    fn resume_without_value_keeps_the_subcommand() {
        let cli = parse_args(&["--resume", "serve"]);
        assert!(
            matches!(cli.command, Some(CliCommand::Serve { .. })),
            "`--resume serve` must not eat the subcommand: {cli:?}"
        );
        assert_eq!(cli.resume_spec().as_deref(), Some("latest"));
        let cli = parse_args(&["--resume=abc", "chat"]);
        assert!(matches!(cli.command, Some(CliCommand::Chat { .. })));
        assert_eq!(cli.resume_spec().as_deref(), Some("abc"));
        // The id sits after `--`: it is never rewritten.
        let args = Cli::normalize_args(["hermes", "chat", "--", "--resume", "x"]);
        assert_eq!(args.last().and_then(|a| a.to_str()), Some("x"));
        assert_eq!(args.len(), 5);
    }

    #[test]
    fn cli_parse_default() {
        let cli = Cli::try_parse_from(vec!["hermes"]).unwrap();
        assert!(cli.command.is_none());
        assert!(!cli.verbose);
    }

    #[test]
    fn cli_parse_model() {
        let cli = Cli::try_parse_from(vec!["hermes", "model", "openai:gpt-4o"]).unwrap();
        match cli.command {
            Some(CliCommand::Model { provider_model, .. }) => {
                assert_eq!(provider_model.as_deref(), Some("openai:gpt-4o"));
            }
            _ => panic!("Expected Model command"),
        }
    }

    #[test]
    fn cli_parse_config_set() {
        let cli = Cli::try_parse_from(vec!["hermes", "config", "set", "model", "gpt-4o"]).unwrap();
        match cli.command {
            Some(CliCommand::Config { action, key, value }) => {
                assert_eq!(action.as_deref(), Some("set"));
                assert_eq!(key.as_deref(), Some("model"));
                assert_eq!(value.as_deref(), Some("gpt-4o"));
            }
            _ => panic!("Expected Config command"),
        }
    }

    #[test]
    fn cli_parse_serve_defaults() {
        let cli = Cli::try_parse_from(vec!["hermes", "serve"]).unwrap();
        match cli.command {
            Some(CliCommand::Serve {
                action,
                host,
                port,
                no_gateway,
                no_cron,
            }) => {
                assert!(action.is_none());
                assert_eq!(host, "127.0.0.1");
                assert_eq!(port, 3000);
                assert!(!no_gateway);
                assert!(!no_cron);
            }
            _ => panic!("Expected Serve command"),
        }
    }

    #[test]
    fn cli_parse_serve_with_flags() {
        let cli = Cli::try_parse_from(vec![
            "hermes",
            "serve",
            "start",
            "--host",
            "127.0.0.1",
            "--port",
            "9090",
            "--no-gateway",
            "--no-cron",
        ])
        .unwrap();
        match cli.command {
            Some(CliCommand::Serve {
                action,
                host,
                port,
                no_gateway,
                no_cron,
            }) => {
                assert_eq!(action.as_deref(), Some("start"));
                assert_eq!(host, "127.0.0.1");
                assert_eq!(port, 9090);
                assert!(no_gateway);
                assert!(no_cron);
            }
            _ => panic!("Expected Serve command"),
        }
    }

    #[test]
    fn cli_parse_cloud_exec() {
        let cli = Cli::try_parse_from(vec![
            "hermes",
            "cloud",
            "exec",
            "--agent-id",
            "agent-123",
            "--env",
            "staging",
            "--attempts",
            "2",
            "run regression checks",
        ])
        .unwrap();
        match cli.command {
            Some(CliCommand::Cloud {
                action,
                agent_id,
                prompt,
                env,
                attempts,
                limit,
                json,
                ..
            }) => {
                assert_eq!(action.as_deref(), Some("exec"));
                assert_eq!(agent_id.as_deref(), Some("agent-123"));
                assert_eq!(prompt.as_deref(), Some("run regression checks"));
                assert_eq!(env.as_deref(), Some("staging"));
                assert_eq!(attempts, Some(2));
                assert_eq!(limit, 20);
                assert!(!json);
            }
            _ => panic!("Expected Cloud command"),
        }
    }

    #[test]
    fn cli_parse_auth_login() {
        let cli = Cli::try_parse_from(vec!["hermes", "auth", "login", "openai"]).unwrap();
        match cli.command {
            Some(CliCommand::Auth {
                action, provider, ..
            }) => {
                assert_eq!(action.as_deref(), Some("login"));
                assert_eq!(provider.as_deref(), Some("openai"));
            }
            _ => panic!("Expected Auth command"),
        }
    }

    #[test]
    fn cli_parse_memory_with_provider() {
        let cli = Cli::try_parse_from(vec!["hermes", "memory", "setup", "redis"]).unwrap();
        match cli.command {
            Some(CliCommand::Memory { action, provider }) => {
                assert_eq!(action.as_deref(), Some("setup"));
                assert_eq!(provider.as_deref(), Some("redis"));
            }
            _ => panic!("Expected Memory command"),
        }
    }

    #[test]
    fn cli_parse_sessions_export() {
        let cli = Cli::try_parse_from(vec!["hermes", "sessions", "export", "--id", "abc"]).unwrap();
        match cli.command {
            Some(CliCommand::Sessions { action, id, .. }) => {
                assert_eq!(action.as_deref(), Some("export"));
                assert_eq!(id.as_deref(), Some("abc"));
            }
            _ => panic!("Expected Sessions command"),
        }
    }

    #[test]
    fn removed_commands_are_rejected() {
        assert!(Cli::try_parse_from(vec!["hermes", "login"]).is_err());
        assert!(Cli::try_parse_from(vec!["hermes", "logout"]).is_err());
        assert!(Cli::try_parse_from(vec!["hermes", "dashboard"]).is_err());
        assert!(Cli::try_parse_from(vec!["hermes", "dump"]).is_err());
        assert!(Cli::try_parse_from(vec!["hermes", "insights"]).is_err());
        assert!(Cli::try_parse_from(vec!["hermes", "clipboard"]).is_err());
        assert!(Cli::try_parse_from(vec!["hermes", "whatsapp"]).is_err());
        assert!(Cli::try_parse_from(vec!["hermes", "claw"]).is_err());
        assert!(Cli::try_parse_from(vec!["hermes", "lumio"]).is_err());
        assert!(Cli::try_parse_from(vec!["hermes", "region"]).is_err());
        assert!(Cli::try_parse_from(vec!["hermes", "subscription"]).is_err());
        assert!(Cli::try_parse_from(vec!["hermes", "codex-models"]).is_err());
        assert!(Cli::try_parse_from(vec!["hermes", "runtime-provider"]).is_err());
        assert!(Cli::try_parse_from(vec!["hermes", "memory-setup"]).is_err());
        assert!(Cli::try_parse_from(vec!["hermes", "pairing"]).is_err());
        assert!(Cli::try_parse_from(vec!["hermes", "webhook"]).is_err());
    }

    #[test]
    fn cli_parse_chat_of_a_closed_terminal_takes_no_text() {
        let args = ["hermes", "--resume=abc", "chat", "--from-topic"];
        let cli = Cli::try_parse_from(Cli::normalize_args(args.map(String::from))).unwrap();
        assert_eq!(cli.resume.as_deref(), Some("abc"));
        assert!(matches!(
            cli.effective_command(),
            CliCommand::Chat {
                query: None,
                from_topic: true,
                ..
            }
        ));
        // A text on the command line is refused: every process list would show it.
        let args = ["hermes", "chat", "--from-topic", "-q", "text"];
        assert!(Cli::try_parse_from(args).is_err());
    }

    #[test]
    fn cli_parse_send_text_to_topic() {
        let cli = Cli::try_parse_from(vec![
            "hermes",
            "send",
            "--to",
            "telegram:1234567890:42",
            "hello topic",
        ])
        .unwrap();
        match cli.command {
            Some(CliCommand::Send {
                to,
                new_topic,
                quiet,
                text,
            }) => {
                assert_eq!(to, "telegram:1234567890:42");
                assert!(new_topic.is_none());
                assert!(!quiet);
                assert_eq!(text.as_deref(), Some("hello topic"));
            }
            _ => panic!("Expected Send command"),
        }
    }

    #[test]
    fn cli_parse_send_new_topic_takes_a_name_with_spaces() {
        let cli = Cli::try_parse_from(vec![
            "hermes",
            "send",
            "--to",
            "telegram:1234567890",
            "--new-topic",
            "Build 7",
            "started",
        ])
        .unwrap();
        match cli.command {
            Some(CliCommand::Send {
                new_topic, text, ..
            }) => {
                assert_eq!(new_topic.as_deref(), Some("Build 7"));
                assert_eq!(text.as_deref(), Some("started"));
            }
            _ => panic!("Expected Send command"),
        }
    }

    #[test]
    fn cli_parse_send_quiet_flag_in_both_forms() {
        for flag in ["-q", "--quiet"] {
            let cli =
                Cli::try_parse_from(vec!["hermes", "send", flag, "--to", "telegram:123", "hi"])
                    .unwrap();
            match cli.command {
                Some(CliCommand::Send { quiet, .. }) => assert!(quiet, "{flag}"),
                _ => panic!("Expected Send command"),
            }
        }
    }

    #[test]
    fn cli_parse_send_text_is_optional_for_stdin() {
        let cli = Cli::try_parse_from(vec!["hermes", "send", "--to", "telegram:123"]).unwrap();
        match cli.command {
            Some(CliCommand::Send { text, .. }) => assert!(text.is_none()),
            _ => panic!("Expected Send command"),
        }
    }

    #[test]
    fn cli_parse_send_requires_a_target() {
        assert!(Cli::try_parse_from(vec!["hermes", "send", "hello"]).is_err());
    }

    /// Names listed on the `Subcommands:` line of the self-guidance block.
    fn guidance_subcommands() -> Vec<String> {
        hermes_agent::agent_loop::HERMES_RS_SELF_GUIDANCE
            .lines()
            .find_map(|line| line.strip_prefix("Subcommands: "))
            .expect("the block has a `Subcommands:` line")
            .split(", ")
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn self_guidance_names_every_clap_subcommand() {
        use clap::CommandFactory;

        let listed = guidance_subcommands();
        let command = Cli::command();
        for sub in command.get_subcommands() {
            let name = sub.get_name();
            if name == "help" {
                continue;
            }
            assert!(
                listed.iter().any(|l| l == name),
                "HERMES_RS_SELF_GUIDANCE does not name the subcommand `{name}`"
            );
        }
        assert!(listed.iter().any(|l| l == "send"));
    }

    #[test]
    fn self_guidance_names_only_real_subcommands() {
        use clap::CommandFactory;

        let command = Cli::command();
        let real: Vec<&str> = command.get_subcommands().map(|s| s.get_name()).collect();
        for name in guidance_subcommands() {
            assert!(
                real.contains(&name.as_str()),
                "HERMES_RS_SELF_GUIDANCE names `{name}`, which is not a subcommand"
            );
        }
    }
}
