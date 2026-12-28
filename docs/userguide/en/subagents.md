# Sub-agents

A sub-agent is a separate agent that does one part of the work. This page shows how to start sub-agents, watch them and correct them.

## Start a sub-agent

Ask for it in plain words, for example: "Check the three modules in parallel with sub-agents." The agent uses the tool `delegate_task`. It can start one task or several at the same time.

To start a background task yourself, use `/background TEXT`.

Each sub-agent can have its own role, model and profile. With a profile it gets the `SOUL.md` of this profile. It never gets the `SOUL.md` of the main agent. A sub-agent cannot start sub-agents of its own.

## Work in the background

In the background mode the main agent does not wait. When a sub-agent ends, the chat starts a new turn with its result. If the chat is busy, the result waits.

Scheduled tasks, the API and `chat -q` have no later turn. There the call waits for the result.

## Watch sub-agents

Ctrl+T opens the list. Enter opens the window of one sub-agent with its task, reasoning, tool calls and answers.

| Key in the window | Result |
|---|---|
| Arrows, PageUp, PageDown, mouse wheel | Scroll |
| Tab | Next sub-agent |
| `e` | Correct the task |
| `x` | Stop the sub-agent |

`/agents` shows the list with sorting, filters, history and a timeline. The lists show only the sub-agents of the open chat. If you leave the chat, its sub-agents continue, and you see them again when you return.

## Correct or stop

| Command | Result |
|---|---|
| `/steer ID TEXT` | Sends a correction to one sub-agent |
| `/stop ID` | Stops one sub-agent |
| `/stop` | Stops the current turn and all background sub-agents |

Ctrl+C stops only the current turn. The background sub-agents continue.

## Set limits

There are no limits by default. You can set them in `config.yaml`:

| Setting | Limit |
|---|---|
| `delegation.max_iterations` | Number of steps |
| `delegation.child_timeout_seconds` | Time without activity |

## Permissions of a sub-agent

A sub-agent cannot ask you a question about a dangerous command. Such a command runs only if an "Always Allow" rule covers it. See [Permissions and risks](permissions.md).

## Where the results are

Hermes keeps the steps in `<home>/subagents/<id>.jsonl`. Only the owner can read this file. After a restart of the program the agent can read a finished report with the tool `subagents`.

---

[Contents](README.md) · Next: [Telegram bot](telegram.md)
