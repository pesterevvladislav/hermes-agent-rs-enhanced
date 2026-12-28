# Commands

This page lists the commands of the program and the commands of the chat. `hermes-rs --help` and `/help` show the same information for your version.

## Commands of the program

Write them after `hermes-rs`.

### Chat and tasks

| Command | Purpose |
|---|---|
| no command | Opens the chat |
| `chat -q "TEXT"` | Runs one request and ends |
| `send` | Sends a message to Telegram |
| `cron` | Runs tasks on a schedule: `list`, `create`, `delete`, `pause`, `resume`, `run`, `history` |
| `sessions` | Lists, exports, renames and deletes saved chats |

### Setup

| Command | Purpose |
|---|---|
| `setup` | Starts the setup wizard |
| `auth` | Signs in and out: `login`, `login-key`, `import`, `logout`, `status` |
| `model` | Shows the models with access and price |
| `config` | Shows, checks and changes settings |
| `profile` | Lists, creates and switches profiles |
| `memory` | Connects a memory service: `setup`, `status`, `off` |

### Tools and extensions

| Command | Purpose |
|---|---|
| `tools` | Turns tools on and off |
| `skills` | Finds, installs and checks skills |
| `plugins` | Installs and updates plugins |
| `mcp` | Manages MCP servers |

### Servers

| Command | Purpose |
|---|---|
| `gateway` | Starts, stops and restarts the bot of the messengers |
| `serve` | Starts the HTTP API with the gateway and the schedule |
| `acp` | Connects an editor |
| `cloud` | Runs agents in the cloud |

### Service

| Command | Purpose |
|---|---|
| `doctor` | Finds problems in the setup |
| `status` | Shows the state |
| `logs` | Shows the log, `-f` follows it |
| `backup`, `import` | Saves the settings and restores them |
| `update`, `version`, `uninstall` | Updates, shows the version, removes the program |
| `completion` | Prints the completion script for your shell |

### Common options

| Option | Purpose |
|---|---|
| `-c`, `--continue` | Opens the newest chat |
| `--resume ID` | Opens a chat by its id |
| `-m MODEL` | Selects the model |
| `-p NAME` | Selects the profile |
| `-v` | Shows more details |
| `--fullscreen` | Uses the full-screen mode |

## Commands of the chat

Type `/` to see the list. Enter runs the marked command.

### Chat and history

| Command | Purpose |
|---|---|
| `/new`, `/clear` | Starts a new chat. In Telegram `/clear` clears the current chat, as `/reset` does |
| `/reset` | Clears the current chat |
| `/retry` | Sends the last message again |
| `/undo`, `/redo`, `/rewind` | Goes back and forward in the messages |
| `/resume [ID]`, `/sessions` | Opens a saved chat |
| `/save`, `/load`, `/export [PATH]` | Saves, loads and exports the chat |
| `/title`, `/history`, `/copy [N]` | Title, messages, copy of an answer |

### Work control

| Command | Purpose |
|---|---|
| `/stop [ID]` | Stops the work or one sub-agent |
| `/steer [ID] TEXT` | Corrects the agent or one sub-agent during the work |
| `/queue TEXT` | Sends the text after the current turn |
| `/background TEXT` | Starts a background task |
| `/agents` | Shows the sub-agents |
| `/restart` | Restarts the program with the same chat |

### Plans, goals and honor

| Command | Purpose |
|---|---|
| `/plan`, `/sync`, `/review`, `/progress` | Works with a [plan](plans-and-goals.md) |
| `/goal` | Works with a [goal](plans-and-goals.md#set-a-goal) |
| `/honor`, `/score`, `/study` | Shows and changes the [score and the lessons](honor.md). `/score` is the same as `/honor` |

### Files and pictures

| Command | Purpose |
|---|---|
| `/cd [PATH]` | Shows or changes the working folder |
| `/diff` | Shows the changes in Git |
| `/rollback [N]` | Restores the files of the last turns |
| `/paste`, `/image PATH` | Attaches a picture |
| `/init [NOTES]` | Writes `AGENTS.md` |

### Model and context

| Command | Purpose |
|---|---|
| `/model [NAME]` | Shows or changes the model |
| `/reasoning` | Hides or shows the reasoning |
| `/usage` | Shows the tokens, the cost and the quota |
| `/context`, `/compress` | Shows the context or compresses it |
| `/memory` | Shows the memory of the agent |
| `/personality` | Shows or changes the personality |

### Settings and tools

| Command | Purpose |
|---|---|
| `/config` | Shows or changes settings |
| `/tools`, `/skills`, `/plugins`, `/mcp` | Shows what is connected |
| `/reload_mcp` | Reads the MCP servers from the settings again |
| `/verbose` | Hides or shows the tool rows |
| `/yolo` | Turns the questions about dangerous commands off or on |
| `/policy` | Manages policies. It needs `HERMES_POLICY_ADMIN_TOKEN`. |
| `/status`, `/help`, `/quit` | State, help, exit |

---

[Contents](README.md) · Next: [Integrations](integrations.md)
