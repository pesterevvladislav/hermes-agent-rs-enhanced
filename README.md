# ⚡ Hermes Agent `v0.2`

**The self-evolving AI agent. One binary. Every platform.**

Rust rewrite of [Hermes Agent](https://github.com/NousResearch/hermes-agent)
by [Nous Research](https://nousresearch.com).

`110,000+ lines of Rust` · `3,600+ tests` · `19 crates` · `~16MB binary`

**[English](./README.md)** · **[Русский](./README_ru.md)** · **[中文](./README_ZH.md)** · **[日本語](./README_JA.md)** ·
**[한국어](./README_KO.md)**



---

> **v0.2 Status:** Core agent loop, 10 LLM providers, 30 tool backends, 17 platform adapters, memory system, and CLI/TUI
> are production-ready.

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

🚀 **Zero dependencies** — Single static binary. No Python, no pip, no Docker. Copy it to a Raspberry Pi, a $3 VPS, or an
air-gapped server and run it.

🧠 **Self-evolution engine** — Multi-armed bandit model selection, long-task planning, and prompt/memory shaping. The
agent gets better the more you use it.

🔌 **17 platforms, 30+ tools, 8 memory backends** — Telegram, Discord, Slack, WhatsApp, Signal, Matrix, and 11 more. File
ops, browser, code execution, vision, voice, web search, Home Assistant, and beyond.

⚡ **True concurrency** — Rust's tokio runtime dispatches tool calls across OS threads. A 30-second browser scrape
doesn't block a 50ms file read. No GIL.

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
│   └── mobile-app/             # Mobile client (Expo React Native — iOS/Android)
└── scripts/                    # Install, CI, and convenience scripts
```

**Key traits:** `LlmProvider` (10 providers) · `ToolHandler` (30+ backends) · `PlatformAdapter` (17 platforms) ·
`TerminalBackend` (6 backends) · `MemoryProvider` (8 plugins) · `AgentService` (local/remote transparent)

**Tool call parsers:** Hermes, Anthropic, OpenAI, Qwen, Llama, DeepSeek, Auto

## CLI Commands

```
hermes                    # Interactive REPL (default)
hermes chat               # Single-shot query
hermes serve              # Start API server + gateway + cron
hermes gateway            # Platform gateway only (no API)
hermes config             # Configuration management
hermes model              # List models (live catalogs and access/price tags)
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

`hermes model` and `/model` list live catalogs for `anthropic`, `openai-codex` and `openai` (with an API key): labels show `[Claude plan]` or `[Codex plan]` for a subscription and `[Paid $in/$out]` (USD per 1M tokens) for an API key. The labels follow the interface language.

## Install

**One-liner** (auto-detects OS and CPU):

```bash
curl -fsSL https://raw.githubusercontent.com/Lumio-Research/hermes-agent-rs/main/scripts/install.sh | bash
```

**From source:**

```bash
cargo install --git https://github.com/Lumio-Research/hermes-agent-rs hermes-cli --locked
```

**Manual download:** grab the binary for your platform
from [Releases](https://github.com/Lumio-Research/hermes-agent-rs/releases).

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

A refusal of the skill guard is written to `<home>/failed-guards`, with secrets masked. `HERMES_REFUSAL_DIR`
(environment or `.env`) names another folder by its full path.

In the Rust TUI, `/goal <objective>` starts a goal. A model checks the result after each turn,
and the TUI continues until the goal is done, blocked, or reaches `goals.max_turns` (20 by
default, up to 255). Use `/goal status`, `/goal pause`, `/goal resume`, and `/goal clear`
to control it. `/save` includes the goal, and `/load` restores an active goal in a paused state.
While background sub-agents work, the goal waits, and the wait costs no goal turn.

#### Stop before the subscription window ends

With a Claude or Codex subscription the program watches the 5-hour window during the work and stops in time, so that
nothing is lost in the middle of a step. It also stops when the agent itself is idle and only background sub-agents
work.

```yaml
limits:
  warn_at: 10  # percent left: no new sub-agent starts
  stop_at: 6   # percent left: the work stops; 0 turns a step off
```

At `stop_at` the program stops all sub-agents and writes the state into the plan file of the chat: the last `.md` file
that the chat changed directly in `docs/tasks` or `docs/plans`, else `<home>/plans/<chat>.md`. The chat enters the mode
`urgent_finalization`: the agent can only read the results of the sub-agents and finish its notes in that file. Then the
program shows the full path of the file in the terminal and in the Telegram topic of the chat, and pauses the goal. In a
chat of the bot the answer ends with the path. The path also comes when the agent did not finish its notes; the text
says so. The mode ends when the window resets.

#### Honor

Honor is a score of the agent from −25 to +25, off by default. The row above the input shows it: one star per 5
points, a half star for the rest, red below zero and green above (`H +4  │  Honor −6 ★⯪`). `H` is the long-term
median over the project, the agent and the reasoning effort; `Honor` is this session, a new session starts at 0.

```yaml
honor:
  enabled: true
  mode: observe          # score, journals and lessons only; `enforce` (default) also closes edits
  lessons_dir: ~/lessons # default: <home>/lessons
```

Only the owner gives honor; the agent never earns it by its own checks.

| Event | Points |
|---|---|
| `/honor +N`, N from 1 to 25 | +N |
| `! <check>` run by the owner was red and is green after an edit that touched no test | +2 |
| `/honor -N`, N from 1 to 25 | −N |
| an edit of the agent broke a check that was green | −5 |
| the owner forbids what the agent did ("never do that again") | −5 |
| the same failed call again without a change | −1 |

In `enforce` mode each full star below zero has a consequence: −5 shows the reasons, −10 asks for the lessons,
−15 closes the file tools until the turn after the lesson is written, −20 until the owner lifts the score above −15 as
well, −25 also stops the turn and pauses the goal until `/goal resume`. The terminal stays open for diagnostics.
Approvals and guards never depend on the score.

- `/honor` shows the scores and the reasons, `/honor on` and `/honor off` switch honor and save the setting. A wrong
  `/honor -10` is taken back with `/honor +10`. In a chat only an admin of the platform can change honor, or a user of
  `allowed_users` when no admin is set; `on` and `off` work there after a restart of the bot.
- A penalty of 3 points or more asks the agent to write a lesson into `lessons_dir`: `What:`, `Why:`, `Right:` and the
  id of the event, with an optional `Match:` line. The program checks the file, and shows the lesson before a similar
  call. `/study` lists the lessons, `/study quiz` asks the agent about one.
- The scores are in `<home>/honor.db`, four journals `honor-{project,agent,effort,session}.jsonl` in
  `/var/log/hermes-rs`. Create that folder and make it writable for your user; without it the lines wait in the database.
- The agent runs as your user, so a process that hides on purpose can still act as you. Honor stops mistakes, not an
  attack.

Ctrl+T opens the list of sub-agents. Enter on a row opens the window of that sub-agent: its task, reasoning, tool calls
and answers as they come. Arrows, PageUp/PageDown and the wheel scroll, Tab shows the next sub-agent, `e` corrects it,
`x` stops it. A background sub-agent that ends starts a new turn of the chat with its result. The dock, this list, the
snapshots (`[` and `]`) and `/agents` show only the sub-agents of the chat that is open in this terminal, so another
chat in another terminal never shows its sub-agents here. A sub-agent of a chat that you left keeps running; it
shows again when you open that chat. The steps are kept in
`<home>/subagents/<id>.jsonl`, readable only by the owner.

`/export [path]` writes the chat as Markdown: text, reasoning, tool calls and tool results. The default file is
`<home>/exports/<session_id>.md`. Enter runs the highlighted slash command, including `/export`.

The status row shows free context tokens. For Claude and Codex subscriptions the right side shows what is left of the
five-hour and the weekly allowance and when each one resets:
`5 hours ▰▰▰▰▰▰▰▱▱▱ 70% left, resets in 2h 35m │ week ▰▰▱▱▱▱▱▱▱▱ 25% left, resets in 8h 35m`. A narrow window shortens
the bars and the words first, down to `left: 5h 70% │ week 25%`; the percents always stay. The colors change below 50%,
25% and 5%. `~` marks old numbers, a dash means that the provider has no data.

`subagents` can retrieve a finished report after restart. Background reviews reuse the chat prompt and have a separate session ID. A `pre_llm_call` command hook runs once per user or child turn, outside background reviews. Return JSON with `context` to add text to the user message, or `decision` set to `block` and a `reason` to stop the turn.

The chat is saved to `<home>/sessions/<session_id>.json` after every step of a turn, so a failed or interrupted turn
keeps its finished steps. The tool `session_search` finds the text of these chats.
`<home>/logs/hermes.log` gets the whole text of each turn as it is: the user message, the system prompt when it is
built, the answer and the reasoning of the model, the arguments and the result of each tool call, each approval
question with its answer, each slash command, each compression and the end of each sub-agent. Nothing is cut and no
secret is removed: a password typed in a command or printed by a tool stands in the log. The file has mode `0600`.
`logging.max_size_mb` (default 5) and `logging.backup_count` (default 3) in `config.yaml` set the size of the file and
the number of old copies (`hermes.log.1`, `hermes.log.2`, ...). `gateway-autostart.log` follows the same limit: it is
checked each time the bot starts.
`hermes-rs --continue` (`-c`) opens the newest chat, `hermes-rs --resume ID` opens one by its id or the start of the id.
In the TUI, `/resume` lists the saved chats and `/resume ID` opens one.

Pictures: Ctrl+V or `/paste` attaches the picture of the clipboard, `/image PATH` (or a dropped path) attaches a file.
The file is checked by its magic bytes (PNG, JPEG, GIF, WebP), copied to `<home>/images` under its content hash and
sent to a model that can see (Claude, Codex, OpenAI, OpenRouter, ollama) as a real picture part. A big picture is scaled
down. The `[Image #N]` chip is one unit: the arrows, the word keys and the mouse stop only before `[` or after `]`, and
one Backspace or Delete removes it, then nothing is sent. The chip of a long paste works the same way. A model that
cannot see gets the `vision_analyze` note when that tool exists, else the draft stays with a message. A photo sent to
the Telegram bot goes the same way.

During a turn the TUI prints the reasoning, the text and the tool calls as they arrive, in time order. `/reasoning`
shows or hides the reasoning, `display.show_reasoning: false` hides it from the start. `/usage` prints the tokens and
the cost of the session and the cache share of the last request.

Ctrl+C or `/stop` interrupts the turn at once: the model request ends and the running command gets SIGTERM, then SIGKILL
after 2 seconds. The finished part of the answer stays in the chat. Ctrl+C leaves background sub-agents running, `/stop`
ends them too.

`/restart` starts hermes-rs again in the same terminal and opens the same chat: the new program file is used, the flags
of the start stay, and the model is the current one. An active goal goes on, a paused goal is resumed, background
sub-agents go on from their last step, and the texts that wait in the queue come back; a queued line that starts with
`/` or `!` is only shown. A `terminal` command that runs in the background lives on, a process whose output hermes-rs
reads is stopped, and the agent gets a note that names them. During a turn `/restart` cuts the turn first, and the note
tells the agent to check the cut call. When the program file is missing, the restart is refused and nothing stops. After
a refused restart the background sub-agents go on in the same process; a sub-agent that the user stopped stays stopped.
In a
bot chat `/restart` answers with the command `hermes-rs gateway restart --detach`.

Enter during a turn puts the text into the queue at the back, and the turn goes on. Ctrl+Enter or Ctrl+X Ctrl+S sends
the
queue now: the text goes behind the queued ones, the turn is interrupted when a plain message waits, and the next turn
takes the plain queued messages from the front up to the first `/command` or `!` shell line, joined by a newline, as one
message. Commands and shell lines go one by one. With an empty input the keys send the queue as it is. The queue header
names the key (`ctrl+enter` or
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
`/plan use <path>` loads an existing plan, `/plan show` prints it. `/sync` compares the active plan with git and
corrects
the marks. The file tools are refused in both turns.

In a `/plan` turn the terminal, `execute_code` and `process_registry` can read but not write: the Linux kernel (
Landlock)
answers "Permission denied" to a command that creates, changes, renames or deletes a file. So `cargo test` and other
builds do not run there. On a kernel older than 6.2 (Landlock ABI 3), or with a Docker, SSH or cloud terminal, the
command is
refused. The ban does not cover file permissions and times, the network, Unix sockets such as `docker.sock`, tools of
MCP
servers, and background sub-agents that were started before the turn. In `/sync` and `/review` turns commands can write,
and
only the prompt forbids it.

`/review [path]` starts a sub-agent with a clean context that compares the plan with the change since the approval and
answers APPROVE or REQUEST_CHANGES. When the goal of a plan looks done, the same review runs by itself. Critical and
major
findings go back to work. After three refusals the goal waits, `/goal resume` gives three more rounds. `/progress` shows
the percent of marked items, the current item, the last review and the goal.

Every tool call is one row: an emoji, the action, its main argument and the time from 0.1 s on, for example
`💻 $ cargo test  12.4s`. A failed call starts with a red `✗` and ends with the reason, for example `[exit 1]`. While a
turn runs, Enter on an empty input opens the output of the last call. Set `display.tool_icons: false` to show `●` in
place of the emoji. The last answer of a turn stands between two bars as wide as the window, under the header
`☤ Hermes`; the reasoning stays above it (first 10 lines, off with `display.show_reasoning: false`).

The row under the input shows the model, the context size, the share of the prompt read from the cache (`◎`), whether
the prompt cache is still live (`●` with the minutes left, `○ cold` after 5 minutes), the mean request time (`◷`), the
speed (`↑`), the age of the chat, the length of the last turn (`⏲`), the time since the last answer (`✓`), the folder
and the git branch. A narrow window shows fewer of them. The rule above the input carries the title of the chat.

When a request reaches 100 000 tokens or half of the model's context window, whichever is lower, an auxiliary model
writes a
summary of the old messages. If that model fails, the history stays unchanged. `session.compression_threshold_tokens`
changes
the 100 000 (`0` leaves only the half of the window), `session.compression_enabled: false` turns the compression off.
`/compress` runs it at once.

Agents in every profile use only `send_message`. Use `platform: "telegram"`, a private
`recipient`, `new_topic` and `message` for the first report. Reuse the returned `channel`
or supply an existing `thread_id` with the recipient. Children share the session topic.

The following commands are for operators outside agent sessions. They also accept text from stdin.

```bash
hermes-rs send --to telegram:CHAT_ID:THREAD_ID "Build finished"
hermes-rs send --to telegram:CHAT_ID --new-topic "Build" "Build started"
```

`--new-topic NAME` creates a topic in a private chat, sends the text there and prints the address of the topic
(`telegram:CHAT_ID:THREAD_ID`), also with `-q`. The bot needs Threaded Mode (BotFather).

The topic that a terminal chat writes to becomes the topic of that chat. A message that you write there comes to the
open terminal as input and interrupts the running turn; a reply to a message of a sub-agent goes to that sub-agent.
When the terminal is closed, the bot runs one turn of the chat in its folder and the answer comes to the topic. A text
from Telegram never approves a dangerous command. The terminal starts the bot when none runs
(`platforms.telegram.autostart: false` turns that off). `platforms.telegram.report_turns: true` also sends the answer
of each terminal turn to the topic. The agent reads its topic with the tool `read_topic`.
`platforms.telegram.base_url: http://HOST:PORT` sends the Bot API requests to your own Bot API server.
A bot that starts (`gateway start` or the start from a terminal) gives no answer to the messages that came while no bot
ran. `gateway restart` of a running bot answers the messages that came during the restart.

The bot token comes from `TELEGRAM_BOT_TOKEN` (environment or `.env`), then from `platforms.telegram.token` in
`config.yaml`. The text is Markdown: `**bold**`, code and links arrive formatted.
`platforms.telegram.parse_markdown: false`
sends it, and the answers of the bot, as plain text.

When Telegram answers 429 (too many requests), `send` writes one line to stderr, for example
`Telegram rate limit on sendMessage: waiting 12 s (wait 1 of 3)`, waits the time that Telegram gave and tries again. It
waits
3 times at most and fails at once when Telegram asks to wait longer than 300 s. `hermes-rs -v send …` (or
`RUST_LOG=hermes_gateway=debug`) shows a `debug` line per request (`Telegram API request`: method, chat, attempt) and
per
sent text (`Telegram message text`: method, chat, message id, length, whether it ends with `…`); the text and the token
are
not logged.

### Telegram bot

`hermes-rs auth login telegram` saves the bot token, `hermes-rs gateway start` starts the bot. `gateway -m MODEL` runs
it
on another model.

`hermes-rs gateway restart --detach [--binary PATH]` replaces the running bot and cuts no work, also when the agent of a
chat runs it. A separate process waits until the bot has no turn, sub-agent, background task or cron job, starts the new
binary (default: the one that runs the command) with the arguments, folder and environment of the old bot, and watches
it
for 15 s. If the new bot does not start, the previous binary starts again from `<home>/backup/hermes-gateway-prev`. The
log is `<home>/logs/gateway-restart.log`. Until the restart the bot answers as usual; there is no time limit for the
wait.
`gateway restart` without `--detach` ends the running turns and starts the bot in this terminal.

```yaml
platforms:
  telegram:
    enabled: true
    token: "BOT_TOKEN"
    allowed_users: ["YOUR_TELEGRAM_ID"]
    home_channel: "YOUR_TELEGRAM_ID"
```

The bot answers only the users in `allowed_users` and `admin_users`, in private chats, in groups and on the buttons that
ask
about a dangerous command. A message of another user is dropped, and the log gets a line with the reason.
`home_channel` (or
`TELEGRAM_HOME_CHANNEL`) is your chat: the agent finds this address in its system prompt when you ask for a message in
Telegram.

With `unauthorized_dm_behavior: pair` a stranger learns that an admin of the platform (`admin_users`) can let him in
with
`/approve <his id>`; nobody is notified. The approval lives until the bot restarts: add the id to `allowed_users` to
keep it.

At every start the bot sets its command menu (the list that Telegram shows after `/`): the commands of the gateway and
of
the slash extensions, without skills, at most 100. It sets it for all chats, private chats and groups. If Telegram
refuses
the menu, the log gets a `warn` line and the bot works on.

Topics: each topic is its own chat for the agent, with its own session, and the answer comes to the same topic. A topic
counts in a forum group, and in a private chat when Telegram marks the message as a topic message. The reply threads of
an
ordinary group are not topics. Topics in a private chat need Threaded Mode, which is set for each bot in BotFather: Mini
App → My bots → the bot → Bot Settings → Threads Settings → Threaded Mode. The General topic of a forum gets answers
without a topic number, as Telegram expects.

While a turn runs, the chat shows its whole course:

- "typing" under the name of the bot until the answer is there;
- one message with a row per tool call (`💻 $ cargo test  12.4s`), the text that the agent writes between the calls, and
  the
  whole reasoning (`💭 Reasoning:`) above the row or the text that follows it. A reasoning that does not fit a message
  goes on
  in the next one, without a title. A full message is closed and the turn goes on in a new one;
- `ℹ️` rows about the turn itself, for example that the context is compressed;
- `⏳ Working — 3 min — running terminal` after 3 minutes, updated every 3 minutes.

After tool calls the answer comes as a new message, so the phone gets a notification. A long answer comes in parts of at
most
4096 characters. The answer keeps its formatting: bold, links, lists, code blocks. The reasoning is never cut or erased:
it
stays in the chat where it was shown, also when the turn fails or is interrupted. A turn with no tool call and no
streamed text
keeps one message: the whole reasoning, and the answer under it. `/reasoning` switches the reasoning off for the
chat, `display.show_reasoning: false` for all chats. A failed turn keeps its rows and text and ends with a short error
text.

Messages during a turn:

- an ordinary message interrupts the turn and runs next;
- `/stop` ends the turn at once, drops the messages that wait and stops the background sub-agents of the chat;
- `/steer TEXT` corrects the turn without a stop: the agent reads TEXT after its next tool call;
- `/status`, `/usage`, `/help` answer at once.

An interrupted turn keeps its rows and text in the chat and in the history, so the agent can go on from there.

The chat runs the commands of the CLI too. `/help` lists all of them. The ones that differ from the CLI:

| Command                     | In the chat                                                                                               |
|-----------------------------|-----------------------------------------------------------------------------------------------------------|
| `/copy [n]`                 | sends the answer as a code block, one tap copies it                                                       |
| `/paste`, `/image PATH`     | take the image from the clipboard or the disk of the computer that runs the bot                           |
| `/init [notes]`             | queues a turn that writes `AGENTS.md` in the folder of the bot                                            |
| `/plan`, `/sync`, `/review` | run a turn that `/stop` ends                                                                              |
| `/cd PATH`                  | changes the folder of the bot process: every chat then works there. With `admin_users` set, only they may |
| `/export NAME`              | writes a file into `<home>/exports` and sends it to the chat. With `admin_users` set, only they may       |
| `/diff`, `/config`          | send a file when the output does not fit one message                                                      |
| `/config set`               | is refused: use `/model`, `/personality` or the config file                                               |

After a restart the bot goes on: chats, their settings (`/model`, `/reasoning`, …) and a turn that the restart cut are
kept in `<home>/gateway/sessions`. A cut turn continues when it is younger than 1 hour. `/yolo` is not kept: after a
restart dangerous commands ask again.

Sub-agents (`delegate_task`) work in the chat too. With `background: true` the call returns the id of the child at once
and
the turn goes on. The child runs after the turn: a new message of the user in this chat, with the lines `id`, `task` and
`result`, wakes the agent when the child ends, and the answer comes as a new turn. If a turn runs at that time, the
message
waits for its end; it does not interrupt the turn, and the chat gets no "Interrupting" note. An ordinary message that
interrupts a turn leaves the children running; `/stop` ends them, and the children ended by `/stop` start no new turn. A
restart of the gateway loses the running children.
Cron jobs, `hermes chat -q` and the API service have no later turn: there `background: true` waits for the children and
returns their results in the answer of the call.

Command approval is a list of patterns, not a sandbox: a command that no pattern knows runs without a question. To
contain the agent, run it in a container or under a separate user.

A sub-agent never gets the `SOUL.md` of the agent that started it. With `profile: <name>` it gets the `SOUL.md` of that
profile; without a profile, or when the profile has no `SOUL.md`, it gets a short built-in text. Its system prompt also
says that it is a sub-agent, names the working folder, and its tool list has no `delegate_task` and no `subagents`,
also when the tool list of the profile or of the call names them. The log line `sub-agent starts` names the session,
the parent, the profile, the model, the number of tools, the source of the identity text and the folder.

A dangerous command waits for a button: the card names the command and the reason. Without an answer in 5 minutes
(`approval.timeout`, seconds) the command does not run. "Allow Session" allows exactly this command until `/new`. A
sub-agent
cannot ask: its dangerous command does not run, unless a rule of "Always Allow" covers it (see below), and the agent
learns
that nobody could be asked.

"Always Allow" (the card names what it remembers, for example `Always Allow: rm in /home/user/work/x`) allows the start
of the command in that folder for good. The rule is the folder plus the start of each command of the line: the program and,
when the second word is a subcommand, that word too (`docker logs web` gives `docker logs`, `rm -rf /tmp/build` gives
`rm`, `git push origin main` gives `git push`). It matches word by word (`rm` allows `rm x`, not `rmdir x`), only in that
folder (not in its subfolders), and a line of several commands runs without a question only when every command of it
has a rule. A redirection (`>`) or a substitution (`$(`, backquote) always asks. The deny rules of `approval.deny` and
the
built-in bans win over a rule of a folder. The rules live in `$HERMES_HOME/approval_allow.yaml` (the folder is the key,
the list of starts is the value) and stay after a restart of the gateway or the TUI; `config.yaml` is not changed. To
take
a rule back, delete its line from the file. `approval.allow_permanent: false` removes the button (the rules in the file
stay valid). The TUI offers the same row "Always allow" with the same text; `/yolo` is the way to allow everything until
the end of the session. A script of `execute_code` has no "Always Allow": the start of a command line says nothing about
a script. A line with a redirection or a substitution gets no "Always Allow" row, because such a line always asks.

A rule of a folder also lets the agents that cannot ask run the command in that folder: sub-agents, cron jobs,
`hermes-rs chat -q` and the API service. The permanent allowlist of the Python Hermes works the same way. A wrapper
program
at the start of a line is the start of the rule: `bash -c '…'` gives `bash`, which allows every `bash` line in that
folder;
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

## Known Risks

1. **"Always Allow" on a wrapper command is wide.** The rule is the start of the line. `bash -c '…'` saves `bash`,
   `sudo -n …` saves `sudo`, `env A=1 …` saves `env`, `timeout 60 …` saves `timeout 60`. After that, every command with
   the same start runs in that folder without a question, also for sub-agents and cron jobs. The deny rules of
   `approval.deny` and the built-in bans still apply. Read the card before you press the button.
   `approval.allow_permanent: false` removes the button.
2. **Without `admin_users`, every allowed user of the bot can move it to any folder.** `/cd PATH` changes the folder for
   all chats. `/export NAME` writes only into `<home>/exports`. Set `admin_users` when more than one person uses the bot.
3. **`MEDIA:/path` lines of the Python Hermes are not read.** Such a line stays text in the chat. The agent sends a file
   with `send_message` (`file` or `files`).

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

Contributions welcome. Read [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) first: it shows how to write a commit and how to
keep keys and personal data out of it. Before submitting a PR:

1. Run the full test suite:
   ```bash
   cargo test --workspace                                    # All crates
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
   bash scripts/ci/protocol-matrix-check.sh # Rust↔TS↔mobile app protocol fixtures compatibility
   ```

3. If you changed `apps/dashboard`:
   ```bash
   cd apps/dashboard && npm run build
   ```

See [AGENTS.md](AGENTS.md) for architecture details and coding conventions.
For multi-client CI/CD operations, see [CI_CD_RUNBOOK.md](CI_CD_RUNBOOK.md).

## License

Unlicense — see [LICENSE](LICENSE).

Based on [Hermes Agent](https://github.com/NousResearch/hermes-agent) by [Nous Research](https://nousresearch.com).
