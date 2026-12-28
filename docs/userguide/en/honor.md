# Honor and lessons

Honor is a score that you give to the agent. A low score limits the agent, and each serious mistake becomes a written lesson. Honor is off by default.

## Turn honor on

Use `/honor on` in the chat, or write it into `config.yaml`:

```yaml
honor:
  enabled: true
  mode: observe
  lessons_dir: ~/lessons
```

| Mode | Result |
|---|---|
| `observe` | Hermes only counts the points and keeps the lessons |
| `enforce` | A low score also limits the agent. This is the default mode. |

## Read the score

The score goes from −25 to +25. One star is 5 points. The row above the input shows it:

```text
H +4  │  Honor −6 ★⯪
```

`Honor` is the score of this session. A new session starts at 0. `H` is the long-term score: the median of three medians, for the project, for the agent and for the reasoning effort.

## How the score changes

Only you give honor. The agent cannot earn it with its own checks.

| Event | Points |
|---|---|
| You send `/honor +N` (N from 1 to 25) | +N |
| Your check `! COMMAND` failed before and passes after an edit that changed no test | +2 |
| You send `/honor -N` (N from 1 to 25) | −N |
| An edit of the agent broke a check that passed before | −5 |
| You forbid what the agent did ("never do that again") | −5 |
| The agent repeats the same failed call without a change | −1 |

To take back a wrong `/honor -10`, send `/honor +10`.

## What a low score does

These steps work only in the `enforce` mode:

| Score | Result |
|---|---|
| −5 | The agent sees the reasons |
| −10 | The agent must write the lessons |
| −15 | The file tools close until the lesson is written |
| −20 | The file tools stay closed until you also lift the score above −15 |
| −25 | The turn stops and the goal pauses until `/goal resume` |

The terminal stays open, so the agent can still look for the cause. Honor never changes approvals and protection rules.

## Lessons

After a penalty of 3 points or more the agent writes a lesson with the parts `What:`, `Why:` and `Right:`. The line `Match:` is optional. Hermes checks the file and shows the lesson before a similar call.

| Command | Result |
|---|---|
| `/honor` | Shows the scores and the reasons |
| `/honor on`, `/honor off` | Turns honor on or off and saves the setting |
| `/study` | Shows the lessons |
| `/study quiz` | Asks the agent about one lesson |

In Telegram only an admin can change honor. If no admin is set, each user from `allowed_users` can do it. In Telegram `on` and `off` take effect only after a restart of the bot.

## Where the data is

- Lessons: the folder `honor.lessons_dir`, by default `<home>/lessons`.
- Scores: `<home>/honor.db`.
- Journals: `honor-project.jsonl`, `honor-agent.jsonl`, `honor-effort.jsonl` and `honor-session.jsonl` in `/var/log/hermes-rs`. Create this folder and let your user write to it. Without the folder the lines wait in the database.

The agent runs as your user. Honor helps against mistakes, not against a program that hides on purpose.

---

[Contents](README.md) · Next: [Commands](commands.md)
