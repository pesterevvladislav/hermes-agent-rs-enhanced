

# ⚡ Hermes Agent `v0.2`

**The self-evolving AI agent. One binary. Every platform.**

Rust rewrite of [Hermes Agent](https://github.com/NousResearch/hermes-agent) by [Nous Research](https://nousresearch.com).

`110,000+ lines of Rust` · `1,428 tests` · `19 crates` · `~16MB binary`

**[English](./README.md)** · **[Русский](./README_ru.md)** · **[中文](./README_ZH.md)** · **[日本語](./README_JA.md)** · **[한국어](./README_KO.md)**



---

> **v0.2 Status:** Core agent loop, 10 LLM providers, 30 tool backends, 17 platform adapters, memory system, and CLI/TUI are production-ready.

## Project Status

This repository is the Lumio Research Rust port of Hermes Agent. The reference
implementation baseline is
[`NousResearch/hermes-agent` `v2026.4.13`](https://github.com/NousResearch/hermes-agent/tree/v2026.4.13),
resolved to commit `1af2e18d408a9dcc2c61d6fc1eef5c6667f8e254`.

The `main` branch includes OpenAI-compatible function tool payload normalization
for strict providers such as DeepSeek, Moonshot/Kimi, SiliconFlow, and other
OpenAI-compatible endpoints. Users on the `v0.1.1` release binaries should build
from `main` or use a release newer than `v0.1.1` for that fix.

## Why Hermes?

🚀 **Zero dependencies** — Single static binary. No Python, no pip, no Docker. Copy it to a Raspberry Pi, a $3 VPS, or an air-gapped server and run it.

🧠 **Self-evolution engine** — Multi-armed bandit model selection, long-task planning, and prompt/memory shaping. The agent gets better the more you use it.

🔌 **17 platforms, 30+ tools, 8 memory backends** — Telegram, Discord, Slack, WhatsApp, Signal, Matrix, and 11 more. File ops, browser, code execution, vision, voice, web search, Home Assistant, and beyond.

⚡ **True concurrency** — Rust's tokio runtime dispatches tool calls across OS threads. A 30-second browser scrape doesn't block a 50ms file read. No GIL.

## Quick Start

```bash
# Install (auto-detects OS and CPU)
curl -fsSL https://raw.githubusercontent.com/Lumio-Research/hermes-agent-rs/main/scripts/install.sh | bash

# Set your API key
echo "ANTHROPIC_API_KEY=sk-..." >> ~/.hermes/.env

# Run interactive session
hermes
```

That's it. You're in an interactive session with tool access, memory, and streaming.

## What Can It Do?

**Chat with any LLM** — switch models mid-conversation:

```
hermes
> /model gpt-4o
> Summarize this repo and find security issues
```

**One-shot tasks** from the command line:

```bash
hermes chat --query "Refactor auth.rs to use the new error types"
```

**Start the full server** — API + platform gateway + cron, all in one:

```bash
hermes serve                          # API + gateway + cron
hermes serve --no-gateway             # API only (for dashboard UI)
hermes serve --no-gateway --no-cron   # API only (minimal)
```

**Multi-platform gateway** — connect Telegram, Discord, Slack, and more simultaneously:

```bash
hermes gateway start
```

**Run anywhere** — Docker, SSH, or remote sandboxes:

```yaml
# ~/.hermes/config.yaml
terminal:
  backend: docker
  image: ubuntu:24.04
```

**MCP + ACP** — connect external tool servers or expose Hermes as one:

```yaml
mcp:
  servers:
    - name: my-tools
      command: npx my-mcp-server
```

**Voice mode** — VAD + STT + TTS pipeline for hands-free interaction.

## Architecture

```
hermes-agent-rs/
├── crates/
│   ├── hermes-cli              # Binary entry point, TUI, slash commands
│   ├── hermes-agent            # Agent loop, LLM providers, memory plugins
│   ├── hermes-core             # Shared types, traits, error hierarchy
│   ├── hermes-intelligence     # Model routing, prompt building, self-evolution
│   ├── hermes-config           # Config loading, YAML/env merging
│   ├── hermes-tools            # 30+ tool backends, approval engine
│   ├── hermes-gateway          # 17 platform adapters, session management
│   ├── hermes-server           # HTTP/WebSocket API server
│   ├── hermes-runtime          # Unified runtime builder (server + gateway + cron)
│   ├── hermes-environments     # Terminal: Local/Docker/SSH/Daytona/Modal/Singularity
│   ├── hermes-mcp              # Model Context Protocol client/server
│   ├── hermes-acp              # Agent Communication Protocol
│   ├── hermes-skills           # Skill management and hub
│   ├── hermes-cron             # Cron scheduling
│   ├── hermes-bus              # In-process message bus (agent service abstraction)
│   ├── hermes-eval             # SWE-bench, Terminal-Bench, YC Bench
│   └── hermes-telemetry        # OpenTelemetry + Prometheus
├── apps/
│   ├── dashboard/              # Web management UI (React + Vite + Tailwind)
│   ├── web-app/                # Web app + Electron desktop shell (macOS/Windows/Linux)
│   └── mobile-app/             # Mobile client (Flutter — iOS/Android)
└── scripts/                    # Install, CI, and convenience scripts
```

**Key traits:** `LlmProvider` (10 providers) · `ToolHandler` (30+ backends) · `PlatformAdapter` (17 platforms) · `TerminalBackend` (6 backends) · `MemoryProvider` (8 plugins) · `AgentService` (local/remote transparent)

**Tool call parsers:** Hermes, Anthropic, OpenAI, Qwen, Llama, DeepSeek, Auto

## CLI Commands

```
hermes                    # Interactive REPL (default)
hermes chat               # Single-shot query
hermes serve              # Start API server + gateway + cron
hermes gateway            # Platform gateway only (no API)
hermes config             # Configuration management
hermes model              # Model / provider management
hermes auth               # Authentication (login/logout/status)
hermes tools              # Tool management
hermes mcp                # MCP server management
hermes skills             # Skill management
hermes plugins            # Plugin management
hermes sessions           # Session management
hermes memory             # Memory provider management
hermes cron               # Cron job management
hermes setup              # Interactive setup wizard
hermes send               # Send a message to a Telegram chat or topic
hermes doctor             # Health check
hermes status             # Running status
hermes version            # Version info
```

Installed [next to Python Hermes](#run-alongside-python-hermes), the same commands start with `hermes-rs`.

## Install

**One-liner** (auto-detects OS and CPU):

```bash
curl -fsSL https://raw.githubusercontent.com/Lumio-Research/hermes-agent-rs/main/scripts/install.sh | bash
```

**From source:**

```bash
cargo install --git https://github.com/Lumio-Research/hermes-agent-rs hermes-cli --locked
```

**Manual download:** grab the binary for your platform from [Releases](https://github.com/Lumio-Research/hermes-agent-rs/releases).

**Docker:**

```bash
docker run --rm -it -v ~/.hermes:/root/.hermes ghcr.io/lumio-research/hermes-agent-rs
```

### Run alongside Python Hermes

Build from the repository root and create the link once. Make sure `~/.local/bin` is on your `PATH`.

```bash
cargo build -p hermes-cli
mkdir -p "$HOME/.local/bin"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs"
hermes-rs setup
hermes-rs
```

Python `hermes` uses `~/.hermes/config.yaml` and `~/.hermes/.env`. The Rust launcher uses
`~/.hermes-rs/config.yaml` and `~/.hermes-rs/.env` by default. Set `HERMES_HOME` on a Rust
invocation to choose another directory.

If you have `master-codex` and `master-opencode` profiles under `~/.hermes-rs/profiles`,
create these links from the repository root to select their config and `.env` files.

```bash
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-codex"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-opencode"
```

A copied Python profile needs provider credentials compatible with the Rust CLI.
Python hooks and command approval rules also need Rust support.
OpenCode Console profiles can use the configured `key_cmd` and Responses API endpoint.
Tool calls in those sessions pass through the Console workspace policy hook.

In the Rust TUI, `/goal <objective>` starts a goal. A model checks the result after each turn,
and the TUI continues until the goal is done, blocked, or reaches `goals.max_turns` (20 by
default, up to 255). Use `/goal status`, `/goal pause`, `/goal resume`, and `/goal clear`
to control it. `/save` includes the goal, and `/load` restores an active goal in a paused state.

`/export [path]` writes the chat as Markdown: text, reasoning, tool calls and tool results. The default file is
`<home>/exports/<session_id>.md`.

The chat is saved to `<home>/sessions/<session_id>.json` after every turn, also after a failed or interrupted one.
`hermes-rs --continue` (`-c`) opens the newest chat, `hermes-rs --resume ID` opens one by its id or the start of the id.
In the TUI, `/resume` lists the saved chats and `/resume ID` opens one.

During a turn the TUI prints the reasoning, the text and the tool calls as they arrive, in time order. `/reasoning`
shows or hides the reasoning, `display.show_reasoning: false` hides it from the start. `/usage` prints the tokens and
the cost of the session and the cache share of the last request.

Ctrl+C or `/stop` interrupts the turn at once: the model request ends and the running command gets SIGTERM, then SIGKILL
after 2 seconds. The finished part of the answer stays in the chat. Ctrl+C leaves background sub-agents running, `/stop`
ends them too.

Enter during a turn puts the text into the queue at the back, and the turn goes on. Ctrl+Enter or Ctrl+X Ctrl+S sends the
queue now: the text goes behind the queued ones, the turn is interrupted when a plain message waits, and the next turn
takes the plain queued messages from the front up to the first `/command` or `!` shell line, joined by a newline, as one
message. Commands and shell lines go one by one. With an empty input the keys send the queue as it is. The queue header names the key (`ctrl+enter` or
`ctrl+x ctrl+s`), and an empty input shows "Press up to edit queued messages" while the queue is not empty. The chord
works in every terminal; Ctrl+X waits for Ctrl+S (any other key, a click or a paste ends the wait; Esc only ends the
wait), but Ctrl+X still cuts a selection and deletes the queue item under edit (Ctrl+S right after it sends the deleted
text now: the text goes to the front of the queue). With a queue item under edit, Enter and the send-now keys put the
text back at the front of the queue; the send-now keys also interrupt the turn unless the text is a `/command`. The
header names `ctrl+enter` only when the terminal answers the kitty keyboard query. Ctrl+Enter needs a terminal with the
kitty keyboard protocol (kitty, WezTerm, iTerm, foot, alacritty). Other terminals send it as Enter. WezTerm sends
Ctrl+Enter as Enter unless `enable_kitty_keyboard = true` is set in `wezterm.lua`.

`/plan <task>` runs a turn that only plans. The answer goes to `.hermes/plans/<date>_<time>-<task>.md` in the working
directory as a checklist, then a menu asks to approve, revise or reject it. Approval starts the plan as a goal.
`/plan use <path>` loads an existing plan, `/plan show` prints it. `/sync` compares the active plan with git and corrects
the marks. The file tools are refused in both turns.

In a `/plan` turn the terminal, `execute_code` and `process_registry` can read but not write: the Linux kernel (Landlock)
answers "Permission denied" to a command that creates, changes, renames or deletes a file. So `cargo test` and other
builds do not run there. On a kernel older than 6.2 (Landlock ABI 3), or with a Docker, SSH or cloud terminal, the command is
refused. The ban does not cover file permissions and times, the network, Unix sockets such as `docker.sock`, tools of MCP
servers, and background sub-agents that were started before the turn. In `/sync` and `/review` turns commands can write, and
only the prompt forbids it.

`/review [path]` starts a sub-agent with a clean context that compares the plan with the change since the approval and
answers APPROVE or REQUEST_CHANGES. When the goal of a plan looks done, the same review runs by itself. Critical and major
findings go back to work. After three refusals the goal waits, `/goal resume` gives three more rounds. `/progress` shows
the percent of marked items, the current item, the last review and the goal.

Every tool call is one row: an emoji, the action, its main argument and the time from 0.1 s on, for example `💻 $ cargo test  12.4s`. A failed call starts with a red `✗` and ends with the reason, for example `[exit 1]`. While a turn runs, Enter on an empty input opens the output of the last call. Set `display.tool_icons: false` to show `●` in place of the emoji. The last answer of a turn stands between two bars as wide as the window, under the header `☤ Hermes`; the reasoning stays above it (first 10 lines, off with `display.show_reasoning: false`).

The row under the input shows the model, the context size, the share of the prompt read from the cache (`◎`), whether the prompt cache is still live (`●` with the minutes left, `○ cold` after 5 minutes), the mean request time (`◷`), the speed (`↑`), the age of the chat, the length of the last turn (`⏲`), the time since the last answer (`✓`), the folder and the git branch. A narrow window shows fewer of them. The rule above the input carries the title of the chat.

When a request reaches 100 000 tokens or half of the model's context window, whichever is lower, an auxiliary model writes a
summary of the old messages. If that model fails, the history stays unchanged. `session.compression_threshold_tokens` changes
the 100 000 (`0` leaves only the half of the window), `session.compression_enabled: false` turns the compression off.
`/compress` runs it at once.

Send a message to a Telegram chat or topic from a script. The text can also come from stdin.

```bash
hermes-rs send --to telegram:CHAT_ID:THREAD_ID "Build finished"
```

The bot token comes from `TELEGRAM_BOT_TOKEN` (environment or `.env`), then from `platforms.telegram.token` in
`config.yaml`. The text is Markdown: `**bold**`, code and links arrive formatted. `platforms.telegram.parse_markdown: false`
sends it, and the answers of the bot, as plain text.

When Telegram answers 429 (too many requests), `send` writes one line to stderr, for example
`Telegram rate limit on sendMessage: waiting 12 s (wait 1 of 3)`, waits the time that Telegram gave and tries again. It waits
3 times at most and fails at once when Telegram asks to wait longer than 300 s. `hermes-rs -v send …` (or
`RUST_LOG=hermes_gateway=debug`) shows a `debug` line per request (`Telegram API request`: method, chat, attempt) and per
sent text (`Telegram message text`: method, chat, message id, length, whether it ends with `…`); the text and the token are
not logged.

### Telegram bot

`hermes-rs auth login telegram` saves the bot token, `hermes-rs gateway start` starts the bot. `gateway -m MODEL` runs it
on another model.

`hermes-rs gateway restart --detach [--binary PATH]` replaces the running bot and cuts no work, also when the agent of a
chat runs it. A separate process waits until the bot has no turn, sub-agent, background task or cron job, starts the new
binary (default: the one that runs the command) with the arguments, folder and environment of the old bot, and watches it
for 15 s. If the new bot does not start, the previous binary starts again from `<home>/backup/hermes-gateway-prev`. The
log is `<home>/logs/gateway-restart.log`. Until the restart the bot answers as usual; there is no time limit for the wait.
`gateway restart` without `--detach` ends the running turns and starts the bot in this terminal.

```yaml
platforms:
  telegram:
    enabled: true
    token: "BOT_TOKEN"
    allowed_users: ["YOUR_TELEGRAM_ID"]
    home_channel: "YOUR_TELEGRAM_ID"
```

The bot answers only the users in `allowed_users` and `admin_users`, in private chats, in groups and on the buttons that ask
about a dangerous command. A message of another user is dropped, and the log gets a line with the reason. `home_channel` (or
`TELEGRAM_HOME_CHANNEL`) is your chat: the agent finds this address in its system prompt when you ask for a message in
Telegram.

With `unauthorized_dm_behavior: pair` a stranger learns that an admin of the platform (`admin_users`) can let him in with
`/approve <his id>`; nobody is notified. The approval lives until the bot restarts: add the id to `allowed_users` to keep it.

At every start the bot sets its command menu (the list that Telegram shows after `/`): the commands of the gateway and of
the slash extensions, without skills, at most 100. It sets it for all chats, private chats and groups. If Telegram refuses
the menu, the log gets a `warn` line and the bot works on.

Topics: each topic is its own chat for the agent, with its own session, and the answer comes to the same topic. A topic
counts in a forum group, and in a private chat when Telegram marks the message as a topic message. The reply threads of an
ordinary group are not topics. Topics in a private chat need Threaded Mode, which is set for each bot in BotFather: Mini
App → My bots → the bot → Bot Settings → Threads Settings → Threaded Mode. The General topic of a forum gets answers
without a topic number, as Telegram expects.

While a turn runs, the chat shows its whole course:

- "typing" under the name of the bot until the answer is there;
- one message with a row per tool call (`💻 $ cargo test  12.4s`), the text that the agent writes between the calls, and the
  whole reasoning (`💭 Reasoning:`) above the row or the text that follows it. A reasoning that does not fit a message goes on
  in the next one, without a title. A full message is closed and the turn goes on in a new one;
- `ℹ️` rows about the turn itself, for example that the context is compressed;
- `⏳ Working — 3 min — running terminal` after 3 minutes, updated every 3 minutes.

After tool calls the answer comes as a new message, so the phone gets a notification. A long answer comes in parts of at most
4096 characters. The answer keeps its formatting: bold, links, lists, code blocks. The reasoning is never cut or erased: it
stays in the chat where it was shown, also when the turn fails or is interrupted. A turn with no tool call and no streamed text
keeps one message: the whole reasoning, and the answer under it. `/reasoning` switches the reasoning off for the
chat, `display.show_reasoning: false` for all chats. A failed turn keeps its rows and text and ends with a short error text.

Messages during a turn:

- an ordinary message interrupts the turn and runs next;
- `/stop` ends the turn at once, drops the messages that wait and stops the background sub-agents of the chat;
- `/steer TEXT` corrects the turn without a stop: the agent reads TEXT after its next tool call;
- `/status`, `/usage`, `/help` answer at once.

An interrupted turn keeps its rows and text in the chat and in the history, so the agent can go on from there.

The chat runs the commands of the CLI too. `/help` lists all of them. The ones that differ from the CLI:

| Command | In the chat |
|---|---|
| `/copy [n]` | sends the answer as a code block, one tap copies it |
| `/paste`, `/image PATH` | take the image from the clipboard or the disk of the computer that runs the bot |
| `/init [notes]` | queues a turn that writes `AGENTS.md` in the folder of the bot |
| `/plan`, `/sync`, `/review` | run a turn that `/stop` ends |
| `/cd PATH` | changes the folder of the bot process: every chat then works there |
| `/diff`, `/config` | send a file when the output does not fit one message |

After a restart the bot goes on: chats, their settings (`/model`, `/reasoning`, …) and a turn that the restart cut are
kept in `<home>/gateway/sessions`. A cut turn continues when it is younger than 1 hour. `/yolo` is not kept: after a
restart dangerous commands ask again.

Sub-agents (`delegate_task`) work in the chat too. With `background: true` the call returns the id of the child at once and
the turn goes on. The child runs after the turn: a new message of the user in this chat, with the lines `id`, `task` and
`result`, wakes the agent when the child ends, and the answer comes as a new turn. If a turn runs at that time, the message
waits for its end; it does not interrupt the turn, and the chat gets no "Interrupting" note. An ordinary message that
interrupts a turn leaves the children running; `/stop` ends them, and the children ended by `/stop` start no new turn. A
restart of the gateway loses the running children.
Cron jobs, `hermes chat -q` and the API service have no later turn: there `background: true` waits for the children and
returns their results in the answer of the call.

Command approval is a list of patterns, not a sandbox: a command that no pattern knows runs without a question. To
contain the agent, run it in a container or under a separate user.

A dangerous command waits for a button: the card names the command and the reason. Without an answer in 5 minutes
(`approval.timeout`, seconds) the command does not run. "Allow Session" allows exactly this command until `/new`. A sub-agent
cannot ask: its dangerous command does not run, unless a rule of "Always Allow" covers it (see below), and the agent learns
that nobody could be asked.

"Always Allow" (the card names what it remembers, for example `Always Allow: rm in /home/user/work/x`) allows the start
of the command in that folder for good. The rule is the folder plus the start of each command of the line: the program and,
when the second word is a subcommand, that word too (`docker logs web` gives `docker logs`, `rm -rf /tmp/build` gives
`rm`, `git push origin main` gives `git push`). It matches word by word (`rm` allows `rm x`, not `rmdir x`), only in that
folder (not in its subfolders), and a line of several commands runs without a question only when every command of it
has a rule. A redirection (`>`) or a substitution (`$(`, backquote) always asks. The deny rules of `approval.deny` and the
built-in bans win over a rule of a folder. The rules live in `$HERMES_HOME/approval_allow.yaml` (the folder is the key,
the list of starts is the value) and stay after a restart of the gateway or the TUI; `config.yaml` is not changed. To take
a rule back, delete its line from the file. `approval.allow_permanent: false` removes the button (the rules in the file
stay valid). The TUI offers the same row "Always allow" with the same text; `/yolo` is the way to allow everything until
the end of the session. A script of `execute_code` has no "Always Allow": the start of a command line says nothing about
a script. A line with a redirection or a substitution gets no "Always Allow" row, because such a line always asks.

A rule of a folder also lets the agents that cannot ask run the command in that folder: sub-agents, cron jobs,
`hermes-rs chat -q` and the API service. The permanent allowlist of the Python Hermes works the same way. A wrapper program
at the start of a line is the start of the rule: `bash -c '…'` gives `bash`, which allows every `bash` line in that folder;
`timeout 60 make` gives `timeout 60`, which allows any command after `timeout 60`. Check the card text before you press
"Always Allow" on such a line.

### Local models with ollama

`model: ollama:<name>` in `config.yaml` or `/model ollama:<name>` uses a local [ollama](https://ollama.com) server. It
needs no key. The address comes from `llm_providers.ollama.base_url`, then `OLLAMA_HOST`, then `http://127.0.0.1:11434`.
The context window comes from `llm_providers.ollama.num_ctx`, then from `num_ctx` of the model. Without both it is the
window of the model, at most 65536 tokens. A larger window needs more memory.

```yaml
model: ollama:qwen:latest
llm_providers:
  ollama:
    num_ctx: 32768
```

## Development

**Prerequisites:** Rust 1.75+, Node.js 20+ (for dashboard/client apps)

```bash
# Build the CLI
cargo build -p hermes-cli

# Run directly (skips cargo lock contention with rust-analyzer)
scripts/hermes

# Run tests
cargo test --workspace

# Lint
cargo clippy --workspace --all-targets -- -D warnings

# Format
cargo fmt --all --check
```

**Dashboard UI** (web management panel):

```bash
cd apps/dashboard
npm install
npm run dev          # Vite dev server with HMR, proxies /api to hermes serve
```

**Client app** (Web + Desktop shared project):

```bash
cd apps/web-app
pnpm install
pnpm dev:web
```

**Electron desktop shell** (Linux / macOS / Windows):

```bash
cd apps/web-app
pnpm dev:desktop
```

Package artifacts:

```bash
pnpm dist
```

Parity checklist is tracked in `apps/web-app/electron/TAURI_PARITY.md`.

**Mobile app** (React Native + Expo — iOS / Android):

```bash
cd apps/mobile-app
pnpm install
pnpm ios            # iOS simulator
pnpm android        # Android emulator
pnpm start          # Expo dev server (Expo Go)
```

Shares types and API client with `apps/web-app`. Features:
- Session list + new chat
- Streaming chat via WebSocket
- Settings (API URL, token) persisted with AsyncStorage

**Protocol SDK** (IDE / external client integration):

```bash
cd sdk/typescript
pnpm install
pnpm build
pnpm test            # protocol contract tests
HERMES_E2E_BASE=http://127.0.0.1:8787 pnpm test:e2e
HERMES_SCHEMA_BASE=http://127.0.0.1:8787 pnpm sync:protocol
```

**One-command local protocol e2e** (auto start/stop `hermes-server`):

```bash
bash scripts/ci/protocol-e2e-local.sh
```

## Contributing

Contributions welcome. Before submitting a PR:

1. Run the full test suite:
   ```bash
   cargo test --workspace                                    # 1,428 tests
   cargo clippy --workspace --all-targets -- -D warnings     # Lint (warnings fail CI)
   cargo fmt --all --check                                   # Format
   ```

2. Run smoke tests:
   ```bash
   bash scripts/ci/smoke.sh          # Release binary smoke check
   bash scripts/ci/keypath-e2e.sh    # Core end-to-end paths
   bash scripts/ci/protocol-sdk-check.sh   # Protocol SDK contracts + optional e2e smoke
   bash scripts/ci/protocol-e2e-local.sh   # Local server + protocol SDK e2e smoke
   bash scripts/ci/electron-check.sh       # Electron shell build check
   bash scripts/ci/mobile-check.sh         # React Native type check + tests
   bash scripts/ci/protocol-matrix-check.sh # Rust↔TS↔Flutter protocol fixtures compatibility
   ```

3. If you changed `apps/dashboard`:
   ```bash
   cd apps/dashboard && npm run build
   ```

See [AGENTS.md](AGENTS.md) for architecture details and coding conventions.
For multi-client CI/CD operations, see [CI_CD_RUNBOOK.md](CI_CD_RUNBOOK.md).

## License

MIT — see [LICENSE](LICENSE).

Based on [Hermes Agent](https://github.com/NousResearch/hermes-agent) by [Nous Research](https://nousresearch.com).
