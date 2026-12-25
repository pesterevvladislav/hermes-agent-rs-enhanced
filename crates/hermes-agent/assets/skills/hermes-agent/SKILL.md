---
name: hermes-agent
description: "Use when the question is about hermes-rs itself, the Rust port of Hermes Agent: its commands, slash commands, home directory, config, logs, login and Telegram send. Not about Python Hermes."
version: 4.3.0
author: hermes-rs
license: MIT
---

# hermes-rs

`hermes-rs` is the Rust port of Hermes Agent: a terminal AI agent with tool calling, skills, memory, a messaging gateway (Telegram and others), an API server and cron. It is built from the workspace `hermes-agent-rs` (binary `hermes`, crate `hermes-cli`) and started by the launcher `scripts/hermes`, which is linked in PATH as `hermes-rs`.

Everything below is about hermes-rs only.

## hermes-rs is not `hermes`

- `hermes-rs` — this program. Home: `$HERMES_HOME`; the launcher sets it to `~/.hermes-rs` when it is unset.
- `hermes` in PATH — another program, Python Hermes, with its own home `~/.hermes`. Its commands, config and skills are not yours. Never use it to inspect or change hermes-rs, and never write into `~/.hermes` for hermes-rs.
- Commands `pm`, `desktop`, `dashboard`, `proxy` and a top-level `login` do not exist in hermes-rs. Log in with `hermes-rs auth login <provider>`.

## Home and files

All paths are under the hermes-rs home (`$HERMES_HOME`, shown in the system prompt as `Home:`).

| Path | What |
|---|---|
| `config.yaml` | settings (model, platforms, tools); `hermes-rs config path` prints it |
| `.env` | environment overrides; `hermes-rs config env-path` prints it |
| `auth/tokens.json` | OAuth tokens (Anthropic, OpenAI Codex); never print or copy it |
| `sessions.db` | session history (SQLite) |
| `sessions/` | one `<session_id>.json` per chat, saved after every turn; `--continue`, `--resume` and `/resume` read it |
| `exports/` | Markdown files of `/export` |
| `logs/hermes.log` | log file; read it first when something fails |
| `skills/` | installed skills, one folder with `SKILL.md` each |
| `memories/` | `MEMORY.md` and `USER.md` of the memory tool |
| `SOUL.md` | identity text of the system prompt |
| `profiles/` | profiles |

## Subcommands

Run as `hermes-rs <command>`. Without a command it starts the interactive session.

- `hermes` interactive session; `chat` (`-q "text"` single query, `--preload-skill NAME`, `--yolo`).
- `serve` API server + gateway + cron (`--host`, `--port`, `--no-gateway`, `--no-cron`; actions start/stop/status); `gateway` platform gateway only (start/stop/status/setup); `cloud` cloud tasks.
- `config` (get/set/show/path/env-path/edit/check/migrate); `model`; `auth` (login/login-key/import/logout/status).
- `tools`; `mcp`; `skills`; `plugins`; `sessions`; `memory`; `cron`; `acp`.
- `setup`; `doctor`; `status`; `logs` (`hermes-rs logs 50`, `-f` to follow); `profile`; `backup`; `import`; `update`; `version`; `completion`; `uninstall`.
- `send` sends a Telegram message (below).

Global flags: `-v/--verbose`, `-C/--config-dir DIR`, `-m/--model provider:model`, `-p/--personality NAME`. `-c/--continue` opens the newest saved chat, `--resume ID` one by its id or the start of the id. Terminal UI flags: `--tui`, `--native`, `--fullscreen`.

## Slash commands

Typed in the interactive session:

`/new` `/reset` `/retry` `/undo` `/model` `/personality` `/skills` `/plugins` `/rewind` `/tools` `/config` `/compress` `/usage` `/stop` `/agents` `/goal` `/steer` `/status` `/save` `/load` `/resume` `/export` `/sessions` `/background` `/verbose` `/yolo` `/reasoning` `/policy` `/plan` `/sync` `/review` `/progress` `/help` `/quit` `/exit`

`/help` prints the same list with a description for each command.

- `/export [path]` writes the chat as Markdown; without a path the file goes to `exports/` of the home.
- `/compress` writes a summary of the old messages at once. It also runs by itself at `session.compression_threshold_tokens` (100000 by default) or at half of the model's context window, whichever is lower, unless `session.compression_enabled` is `false`.
- `/plan <task>` runs a turn that only plans and saves the checklist to `.hermes/plans/` of the working directory; a menu then asks to approve, revise or reject. Approval starts the plan as a goal. `/plan use <path>` loads an existing plan, `/plan show` prints it. The file tools are refused in that turn, and the kernel (Landlock) refuses every file write of a command, so builds and tests do not run there.
- `/sync` compares the active plan with git and corrects its marks. `/progress` shows the percent, the current item, the last review and the goal.
- `/review [path]` starts a sub-agent with a clean context that checks the plan against the change. A goal that came from a plan ends only after such a review approves it.

Keys during a turn: Enter puts the text into the queue; Ctrl+Enter stops the turn and sends the text as the next one (only in terminals with the kitty keyboard protocol); Ctrl+C stops the turn and leaves background sub-agents running; `/stop` stops them too.

## Local models

`model: ollama:<name>` in `config.yaml` or `/model ollama:<name>` uses a local ollama server without a key. The address comes from `llm_providers.ollama.base_url`, then `OLLAMA_HOST`, then `http://127.0.0.1:11434`. `llm_providers.ollama.num_ctx` sets the context window.

## Login

- Claude subscription: `hermes-rs auth login anthropic`; Anthropic API key: `hermes-rs auth login-key anthropic`.
- Codex subscription: `hermes-rs auth login openai-codex`.
- Telegram bot: `hermes-rs auth login telegram` saves the bot token into `config.yaml` (`platforms.telegram.token`) and enables the platform. The gateway uses only this config token. `hermes-rs send` takes `TELEGRAM_BOT_TOKEN` (environment or `.env`) first and `platforms.telegram.token` second.
- The bot (`hermes-rs gateway start`, `-m MODEL` for another model) answers only `platforms.telegram.allowed_users` and `admin_users`, in private chats and in groups. A dropped message leaves a line in the log.
- In the bot chat a message during a turn interrupts it and runs next, `/stop` ends the turn, `/steer TEXT` corrects it without a stop, `/reasoning` switches the shown reasoning. A dangerous command waits for a button for `approval.timeout` seconds (300 by default), then it does not run.
- `hermes-rs auth status` shows what is logged in.

## Send a Telegram message

```
hermes-rs send --to telegram:CHAT_ID[:THREAD_ID] [-q] [TEXT]
echo "text" | hermes-rs send -q --to telegram:CHAT_ID:THREAD_ID
```

- `CHAT_ID:THREAD_ID` puts the message into a forum topic; text longer than 4096 characters is split.
- The user's chat is `platforms.telegram.home_channel` (or `TELEGRAM_HOME_CHANNEL`); the system prompt names it. Without it, ask the user for the address and never take one from an example.
- `TEXT` comes from the argument; when it is absent, from stdin.
- `-q/--quiet` prints nothing on success. A failure prints the error and exits with code 1.
- Only `telegram:` targets exist. The bot token comes from `TELEGRAM_BOT_TOKEN` (environment or `.env`) first, then from `platforms.telegram.token` in `config.yaml` (see Login).

## Troubleshooting

1. Read `logs/hermes.log` in the hermes-rs home (`hermes-rs logs 100`). The interactive session, `chat`, `setup`, `model`, `acp` and `send` write there; other commands print their log lines to the terminal.
2. `hermes-rs doctor` checks dependencies and configuration; `hermes-rs status` shows the running state; `hermes-rs config check` validates `config.yaml`.
3. "Account limits need ... login" or an auth error: run `hermes-rs auth login <provider>` and check `hermes-rs auth status`.
4. A skill or memory entry looks missing: they live in `skills/` and `memories/` of the hermes-rs home, not in `~/.hermes`.
5. A send fails: the error text names the cause (no token, wrong target, Telegram API answer). `send` reads `TELEGRAM_BOT_TOKEN` first, so a stale value in the environment or `.env` wins over `config.yaml`; the gateway uses only the `config.yaml` token. Fix the config token with `hermes-rs auth login telegram`.
6. The answer `message thread not found` means that another bot created the topic. Use a topic created by the bot whose token `send` uses, or send without `THREAD_ID`.
