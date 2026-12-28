# Permissions and risks

Hermes runs commands on your computer. This page explains when it asks you first, what each button allows and which risks stay.

## When Hermes asks

Before a dangerous command Hermes shows the command and the reason. In Telegram the question waits for 5 minutes, then the command is refused. `approval.timeout` sets this time in seconds. In the terminal the question has no time limit.

Sub-agents, scheduled jobs, `chat -q` and the API cannot ask. There a dangerous command runs only if an "Always Allow" rule covers it.

> **This is not a sandbox.** Hermes compares the command with a list of patterns. A command that no pattern knows runs without a question. To isolate the agent, run it in a container or under a separate user.

## What each choice allows

| Choice | What it allows | How long |
|---|---|---|
| Allow Session | Exactly this command | In Telegram until `/new`, in the terminal until you close the program |
| Always Allow | All commands with the same start in this folder | Permanently, also after a restart |
| `/yolo` | All commands without a question, except the forbidden ones | In Telegram until `/new` or a restart, in the terminal until you close the program |

## How Always Allow works

The rule is the folder plus the start of the command. The card shows what Hermes will remember, for example `Always Allow: rm in /home/user/work/x`.

| Your command | Hermes remembers |
|---|---|
| `git push origin main` | `git push` |
| `docker logs web` | `docker logs` |
| `rm -rf /tmp/build` | `rm` |

- The rule works only in this folder, not in its subfolders.
- Hermes compares whole words: `rm` allows `rm x`, but not `rmdir x`.
- If a line has several commands, each of them needs a rule.
- A line with a redirection (`>`) or a substitution (`$(…)`) always asks.
- A script of `execute_code` cannot get a permanent rule.
- Sub-agents, scheduled jobs, `chat -q` and the API use the same rules.

## Take a rule back

The rules are in `<home>/approval_allow.yaml`. Delete the line of the rule.

`approval.allow_permanent: false` removes the "Always Allow" button. The rules in the file stay valid.

## Forbid a command

Add a pattern to `approval.deny` in `config.yaml`. `*` replaces any text, `?` replaces one character:

```yaml
approval:
  deny:
    - "git push --force*"
```

These rules and the built-in bans are stronger than "Always Allow" and `/yolo`.

## Known risks

1. **"Always Allow" on a wrapper command is very wide.** `bash -c '…'` saves `bash`, `sudo -n …` saves `sudo`, `env A=1 …` saves `env`, `timeout 60 …` saves `timeout 60`. After that, each command with this start runs in the folder without a question. Read the card before you press the button.
2. **Without `admin_users`, each allowed user of the bot can move it to any folder.** `/cd PATH` changes the folder for all chats. Set `admin_users` when more than one person uses the bot.
3. **The log holds passwords.** `<home>/logs/hermes.log` keeps commands and their output as they are.
4. **`MEDIA:/path` lines of Python Hermes do not work.** Such a line stays text. The agent sends files with `send_message`.

If the skill guard refuses a skill, Hermes writes the refusal into `<home>/failed-guards` and hides the secrets in it. `HERMES_REFUSAL_DIR` sets another folder.

---

[Contents](README.md) · Next: [Honor and lessons](honor.md)
