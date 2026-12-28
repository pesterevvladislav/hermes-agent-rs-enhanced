# Sessions and history

This page shows how to continue an old chat, save it as a file, undo changes and keep a long chat fast.

## Continue a chat

Hermes saves the chat after each step. If a turn fails or you stop it, the finished steps stay.

| Command | Result |
|---|---|
| `hermes-rs -c` | Opens the newest chat |
| `hermes-rs --resume ID` | Opens a chat by its id or by the start of the id |
| `/resume`, `/sessions` | Shows the saved chats |
| `/resume ID` | Opens one of them |

The agent can also search the text of old chats with the tool `session_search`.

## Manage the current chat

| Command | Result |
|---|---|
| `/new` | Starts a new chat |
| `/reset` | Clears the current chat |
| `/retry` | Sends the last message again |
| `/title [NAME]` | Shows or changes the title |
| `/history` | Shows the messages |
| `/copy [N]` | Copies an answer |
| `/save`, `/load` | Saves the chat or loads a saved one |

`/load` restores an active goal in a paused state.

## Undo messages and file changes

| Command | Result |
|---|---|
| `/undo` | Removes the last exchange |
| `/redo` | Puts it back |
| `/rewind` | Goes back to a message that you choose |
| `/rollback [N]` | Restores the files that the last turns changed |
| `/diff [staged\|all] [--stat] [PATH]` | Shows the changes in Git |

`/rollback` knows only the changes of the tools `write_file` and `patch`. It cannot undo what a terminal command did.

## Export a chat

`/export [PATH]` writes the chat as Markdown: text, reasoning, tool calls and results. The default file is `<home>/exports/<session_id>.md`.

Read the file before you share it. It can hold passwords and private data.

## Keep a long chat fast

`/context` shows how full the context window is. Hermes compresses the chat when a request reaches 100,000 tokens or half of the window of the model, whichever is lower. A second model writes a summary of the old messages. If that fails, the history does not change.

| Setting in `config.yaml` | Result |
|---|---|
| `session.compression_threshold_tokens: 60000` | Compresses earlier |
| `session.compression_threshold_tokens: 0` | Uses only the limit of half the window |
| `session.compression_enabled: false` | Turns automatic compression off |

`/compress` compresses the chat at once.

You can also use the billion-context proxy. If `config.yaml` holds the address `http://127.0.0.1:8787/bili/`, the proxy does the compression. The start script starts `bili` when it does not run. The proxy keeps running after you close Hermes.

## Give the agent permanent instructions

Hermes reads the rules of the project from `AGENTS.md`, `AGENTS.override.md`, `CLAUDE.md` and `.cursorrules`. `/init` creates or updates `AGENTS.md`.

`/memory` shows what the agent remembers between chats. `hermes-rs memory setup` connects an external memory service.

## Where the files are

| File | Contents |
|---|---|
| `<home>/sessions/<session_id>.json` | The chat |
| `<home>/exports/` | Exported chats |
| `<home>/images/` | Attached pictures |
| `<home>/logs/hermes.log` | The log |

**The log holds everything as it is**: messages, answers, commands and their output. A password in a command is visible there. Only the owner of the file can read it. Never attach the whole log to a public issue.

`logging.max_size_mb` sets the size of the log file (default 5), `logging.backup_count` sets the number of old copies (default 3).

---

[Contents](README.md) · Next: [Plans and goals](plans-and-goals.md)
