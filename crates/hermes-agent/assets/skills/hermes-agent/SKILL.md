---
name: hermes-agent
description: "Use when the question is about hermes-rs itself, the Rust port of Hermes Agent: its commands, slash commands, home directory, config, logs, login and Telegram send. Not about Python Hermes."
version: 4.17.0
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
| `sessions/` | one `<session_id>.json` per terminal chat, saved after every step of a turn; `--continue`, `--resume` and `/resume` read it |
| `sessions.db` | SQLite index of the tool `session_search`; each search first takes in the new and changed files of `sessions/` |
| `subagents/` | per sub-agent `<id>.json` (task, status, tokens) and `<id>.jsonl` (its messages and tool results, one per line, written while it works) |
| `exports/` | Markdown files of `/export` |
| `logs/hermes.log` | log file; read it first when something fails |
| `skills/` | installed skills, one folder with `SKILL.md` each |
| `memories/` | `MEMORY.md` and `USER.md` of the memory tool |
| `honor.db`, `honor_agent_id` | scores of `/honor`; closed for your tools while honor is on |
| `lessons/` | lessons after honor penalties, unless `honor.lessons_dir` names another folder |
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

`/new` `/reset` `/retry` `/undo` `/model` `/personality` `/skills` `/plugins` `/rewind` `/tools` `/config` `/compress` `/usage` `/stop` `/restart` `/agents` `/goal` `/steer` `/status` `/save` `/load` `/resume` `/export` `/sessions` `/background` `/verbose` `/yolo` `/reasoning` `/honor` `/study` `/policy` `/plan` `/sync` `/review` `/progress` `/help` `/quit` `/exit`

`/help` prints the same list with a description for each command.

- Ctrl+V or `/paste` attaches the picture of the clipboard; `/image PATH` or a dropped path attaches a file. The picture is copied to `<home>/images` and sent to the model as a real picture when the model can see; the `[Image #N]` chip is one unit for the cursor, one Backspace or Delete drops it.
- `/export [path]` writes the chat as Markdown; without a path the file goes to `exports/` of the home.
- Enter runs the highlighted slash command. Type `/export` or select it to keep the chat open.
- The status row shows free context tokens and, for Claude and Codex subscriptions, what is left of the five-hour and the weekly allowance with a countdown to each reset (`5 hours ▰▰▰▰▰▰▰▱▱▱ 70% left, resets in 2h 35m`). A narrow window shows a shorter form, the percents always stay. Colors change below 50%, 25% and 5%. Use `/usage` for details.
- `subagents` with action `result` can read a completed report after restart. A background review reuses the chat prompt under a separate review session.
- A configured `pre_llm_call` command runs once per chat or child turn. Return JSON with `context` to append text or `decision: block` and `reason` to stop the turn. Reviews skip this event.
- `/compress` writes a summary of the old messages at once. It also runs by itself at `session.compression_threshold_tokens` (100000 by default) or at half of the model's context window, whichever is lower, unless `session.compression_enabled` is `false`.
- `/plan <task>` runs a turn that only plans and saves the checklist to `.hermes/plans/` of the working directory; a menu then asks to approve, revise or reject. Approval starts the plan as a goal. `/plan use <path>` loads an existing plan, `/plan show` prints it. The file tools are refused in that turn, and the kernel (Landlock) refuses every file write of a command, so builds and tests do not run there.
- `/sync` compares the active plan with git and corrects its marks. `/progress` shows the percent, the current item, the last review and the goal.
- `/review [path]` starts a sub-agent with a clean context that checks the plan against the change. A goal that came from a plan ends only after such a review approves it.
- `/honor` shows the honor of the agent, −25 to +25, one star per 5 points. `/honor on` and `/honor off` switch it (`honor.enabled`, off by default; `honor.mode` is `enforce` or `observe`). Only the owner gives honor: `/honor +10` or `/honor -10` (1 to 25 points), or his own `! <check>` that turned green. You cannot earn it and must not try to run these commands: they are refused without the owner. Below zero follow the honor note in the user message: −10 read the matching lessons, −15 the file tools are closed until the lesson is written, −20 until the owner lifts the score above −15 too, −25 the goal is paused until `/goal resume`. Do not edit through the terminal while the file tools are closed.
- A lesson that an honor note asks for goes into a `.md` file of `honor.lessons_dir` with the event id and the lines `What:`, `Why:`, `Right:`; an optional `Match:` line (tool name and words of its arguments) shows the lesson before a similar call. First look for a similar lesson and sharpen it. `/study` lists lessons and open debts.

- With a Claude or Codex subscription the program watches the 5-hour window. At `limits.warn_at` percent left (10 by default) no new sub-agent starts. At `limits.stop_at` percent left (6 by default) it stops all sub-agents, writes the state into the plan file of the chat and enters the mode `urgent_finalization`: read the results of the sub-agents, finish the notes in that file, then call the tool `urgent_finalization`. The program shows the full path of the file to the user and pauses the goal. 0 turns a step off. The mode ends when the window resets.

- Ctrl+T opens the list of sub-agents. Enter on a row opens the window of that sub-agent: its task, reasoning, tool calls and answers as they come. Arrows and PageUp/PageDown scroll, Tab shows the next sub-agent, `e` corrects it, `x` stops it. The dock, this list, the snapshots and `/agents` show only the sub-agents of the chat that is open in this terminal; a sub-agent of a chat that you left keeps running and shows again when you open that chat.
- A background sub-agent that ends starts a new turn of the chat with its result, so nobody has to ask for it. An active goal waits while sub-agents work, and the wait costs no goal turn. A sub-agent starts no sub-agents of its own: it has no `delegate_task` and no `subagents` tool, also when the tool list of its profile names them. A sub-agent never gets the `SOUL.md` of its parent: with `profile` it gets the `SOUL.md` of that profile, else a short built-in text. Its system prompt says that it is a sub-agent and names the working folder. The log line `sub-agent starts` names its profile, model, tool count and the source of its identity text.

Keys during a turn: Enter puts the text into the queue; Ctrl+Enter stops the turn and sends the text as the next one (only in terminals with the kitty keyboard protocol); Ctrl+C stops the turn and leaves background sub-agents running; `/stop` stops them too.

`/restart` replaces the process with a new one in the same terminal and opens the same chat (new program file, same flags, current model). The goal goes on, background sub-agents go on from their last step, queued texts come back (a queued `/` or `!` line is only shown), background `terminal` commands live on. The agent gets a note after the restart; a call that the restart cut must be checked before a repeat. A missing program file refuses the restart. After a refused restart the background sub-agents go on in the same process; a sub-agent that the user stopped stays stopped. In a bot chat `/restart` only names the command `hermes-rs gateway restart --detach`.

## Local models

`model: ollama:<name>` in `config.yaml` or `/model ollama:<name>` uses a local ollama server without a key. The address comes from `llm_providers.ollama.base_url`, then `OLLAMA_HOST`, then `http://127.0.0.1:11434`. `llm_providers.ollama.num_ctx` sets the context window.

A provider with `key_cmd` and `discover_models: true` (default) loads its live model catalog for `/model` and `hermes model` instead of a static `models:` list. Console catalog entries carry `[Free]`, `[Go plan]` or `[Paid $in/$out]` labels. Live catalogs for `anthropic`, `openai-codex` and `openai` (with an API key) show `[Claude plan]`, `[Codex plan]` or `[Paid $in/$out]` (USD per 1M tokens from models.dev). The labels follow the interface language.

## Login

- Claude subscription: `hermes-rs auth login anthropic`; Anthropic API key: `hermes-rs auth login-key anthropic`.
- Codex subscription: `hermes-rs auth login openai-codex`.
- Telegram bot: `hermes-rs auth login telegram` saves the bot token into `config.yaml` (`platforms.telegram.token`) and enables the platform. The gateway uses only this config token.
- The bot (`hermes-rs gateway start`, `-m MODEL` for another model) answers only `platforms.telegram.allowed_users` and `admin_users`, in private chats and in groups. A dropped message leaves a line in the log.
- In the bot chat a message during a turn interrupts it and runs next, `/stop` ends the turn, `/steer TEXT` corrects it without a stop, `/reasoning` switches the shown reasoning. A dangerous command waits for a button for `approval.timeout` seconds (300 by default), then it does not run.
- `hermes-rs auth status` shows what is logged in.

## Send a Telegram message

Use only `send_message` for Telegram. Never run a shell command to send.
For a requested first report use `platform=telegram`, `recipient=CHAT_ID`, `new_topic=NAME` and `message=TEXT`.
Reuse the returned `channel` for all reports and children. An existing topic also accepts `recipient` and `thread_id`.
If delivery fails after creation, reuse the created topic. Never create a second topic.

- The user's chat is `platforms.telegram.home_channel` (or `TELEGRAM_HOME_CHANNEL`); the system prompt names it. Without it, ask the user for the address and never take one from an example.
- Check for delivered status. A failed report must not be retried through a shell.

## The Telegram topic of a terminal chat

- The first `send_message` of a terminal chat into a topic makes that topic the topic of the chat. A topic has one chat. Each message of an agent starts with its mark: `[master]`, or `[coder, TITLE]` for a sub-agent (`title` of `delegate_task`, else the start of its task).
- A message that the user writes in the topic comes to the open terminal as the input `[Telegram] TEXT`. During a turn it interrupts the turn; the goal stays active and the sub-agents work on. Messages that come together make one input. A message of another day starts with `(sent DATE UTC)`.
- A reply to a message of a sub-agent goes to that sub-agent, which goes on with its history. When the sub-agent has ended, the reply comes to the chat.
- `/stop` and `/steer TEXT` in the topic work as in the terminal. Other slash commands get the answer that they are for the terminal. A text from Telegram never approves a dangerous command: the command is refused and the text is the reason. It does answer a plain question of the agent.
- The final answer of a turn that a Telegram message started goes to the topic. `platforms.telegram.report_turns: true` sends the answer of each terminal turn too. A turn in which the agent wrote to the topic itself sends nothing more.
- The terminal is closed: the bot starts the chat in its folder, runs one turn for all waiting messages and saves it; `hermes-rs --resume=ID` shows that turn. A dangerous command is refused there. A chat that cannot start (no folder, deleted chat) puts the error into the topic one time.
- The bot must run for this. A terminal starts it when no bot runs; `platforms.telegram.autostart: false` turns that off.
- A bot that starts (`gateway start` or the start from a terminal) gives no answer to the Telegram messages that came while no bot ran. `gateway restart` of a running bot answers the messages that came during the restart.
- `platforms.telegram.base_url: http://HOST:PORT` sends the Bot API requests to a server of the operator (http or https only). A bare address gets the path `/bot`; a path is used as written.
- The tool `read_topic` (`limit`, `topic`) gives the last messages of the topic of the chat, also to a sub-agent. A topic of another chat is refused.
- `hermes-rs sessions delete` and `prune` free the topic of the deleted chat.

## Troubleshooting

1. Read `logs/hermes.log` in the hermes-rs home (`hermes-rs logs 100`). The interactive session, `chat`, `setup`, `model`, `acp` and `send` write there; other commands print their log lines to the terminal. Each tool call of an agent writes the line `tool call` at its start: session, tool name, main argument (`args`) and the whole JSON of the arguments (`arguments`). The lines `turn started`, `user message` (`text`), `system prompt built` (`text`), `LLM response` (tokens, time, `reasoning`, `text`), `tool result` (time, size, error text, the whole output in `result`; `is_error=true` for a failed call, with `exit_code=N` for a failed command) and `turn ended` or `turn failed` follow the turn while it still runs. A call that an interrupt cancelled before its start writes `tool call not started`. Other lines: `approval question` and `approval answer`, `slash command`, `sub-agent starts` and `sub-agent ends` (`status`, `turns`, `error`, `result`). The log holds each text whole and as it is, so one record can take many lines, and a password typed in a command or printed by a tool stands in the log. `logging.max_size_mb` (default 5) and `logging.backup_count` (default 3) in `config.yaml` set the size of `hermes.log` and the number of old copies `hermes.log.N`; `gateway-autostart.log` follows the same limit at each start of the bot.
2. `hermes-rs doctor` checks dependencies and configuration; `hermes-rs status` shows the running state; `hermes-rs config check` validates `config.yaml`.
3. "Account limits need ... login" or an auth error: run `hermes-rs auth login <provider>` and check `hermes-rs auth status`.
4. A skill or memory entry looks missing: they live in `skills/` and `memories/` of the hermes-rs home, not in `~/.hermes`.
5. Report delivery errors locally. Only status delivered confirms delivery.
6. If Telegram rejects the topic, verify that this session uses its own bot and that the bot supports topics. Never send to the private chat root.
