# Plans and goals

This page shows how to approve a plan before the agent changes files, and how to let it work until the task is done.

## Make a plan first

```text
/plan Add a search by session title
```

The agent studies the task and answers with a checklist. Hermes saves it to `.hermes/plans/<date>_<time>-<task>.md` in the working folder. Then you approve the plan, send it back or reject it. An approved plan becomes a goal, and the work starts.

| Command | Result |
|---|---|
| `/plan use PATH` | Loads an existing plan |
| `/plan show` | Shows the current plan |
| `/progress` | Shows the percent of finished items, the current item, the last review and the goal |
| `/sync` | Compares the plan with Git and corrects the marks |
| `/review [PATH]` | Asks a sub-agent with a clean context to check the work |

## Set a goal

A goal makes the agent continue without your messages. After each turn a model checks the result. The work ends when the goal is done, something blocks it or the turn limit is reached.

| Command | Result |
|---|---|
| `/goal TEXT` | Sets a goal without a plan |
| `/goal status` | Shows the state |
| `/goal pause`, `/goal resume` | Stops the work and continues it |
| `/goal clear` | Removes the goal |
| `/goal add TEXT`, `/goal remove N` | Adds or removes a condition of the goal |
| `/goal subgoals` | Shows the conditions |

`goals.max_turns` sets the limit: 20 turns by default, 255 at most. While background sub-agents work, the goal waits and uses no turns.

## Automatic review

When a plan looks finished, the review starts by itself. It answers `APPROVE` or `REQUEST_CHANGES`. The agent gets the critical and major findings and corrects them. After three refusals the goal pauses. `/goal resume` gives three more attempts.

## What the agent cannot do during a plan

During `/plan` and `/sync` the file tools are closed. During `/plan` the Linux kernel (Landlock) also stops terminal commands that create, change, rename or delete files. Therefore builds and `cargo test` do not run there.

Landlock needs Linux 6.2 or newer. On an older kernel, and with a Docker, SSH or cloud terminal, Hermes refuses such commands.

The protection does **not** cover:

- permissions and times of files;
- the network;
- Unix sockets, for example `docker.sock`;
- tools of MCP servers;
- background sub-agents that started before the plan.

During `/sync` and `/review` terminal commands can write files. Only the instruction to the model forbids it.

## Stop before the quota ends

With a Claude or Codex subscription Hermes watches the 5-hour quota and stops in time, so that no step is lost.

```yaml
limits:
  warn_at: 10
  stop_at: 6
```

| Setting | At this percent left |
|---|---|
| `warn_at` | No new sub-agent starts |
| `stop_at` | The work stops and the state is saved |

The value `0` turns this limit off. At `stop_at` this happens:

1. Hermes stops all sub-agents and writes the state into the plan file of the chat.
2. The agent finishes its notes in this file. It can do nothing else.
3. Hermes shows the path of the file in the terminal and in Telegram.
4. The goal pauses until you continue it. The restriction ends when the quota resets.

The plan file is the last `.md` file that the chat changed in `docs/tasks` or `docs/plans`. If there is none, Hermes uses `<home>/plans/<chat>.md`.

---

[Contents](README.md) · Next: [Sub-agents](subagents.md)
