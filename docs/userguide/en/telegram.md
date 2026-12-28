# Telegram bot

This page shows how to connect your own bot, choose who can use it and give tasks from your phone.

## Set up the bot

1. Create a bot in [@BotFather](https://t.me/BotFather) and copy its token.
2. Save the token: `hermes-rs auth login telegram`.
3. Add your numeric Telegram id to `<home>/config.yaml`:

```yaml
platforms:
  telegram:
    enabled: true
    allowed_users: ["YOUR_TELEGRAM_ID"]
    admin_users: ["YOUR_TELEGRAM_ID"]
    home_channel: "YOUR_TELEGRAM_ID"
```

4. Start the bot:

```bash
hermes-rs gateway start
```

To run the bot on another model, use `hermes-rs gateway -m MODEL start`.

`home_channel` is your chat. The agent writes there when you ask it for a message in Telegram. The variable `TELEGRAM_HOME_CHANNEL` does the same.

## Choose who can use the bot

The bot answers only the users from `allowed_users` and `admin_users`. This rule applies in private chats, in groups and to the approval buttons. The bot drops messages of other people and writes the reason to the log.

**Set `admin_users` when more than one person uses the bot.** Without it, each allowed user can change the working folder for all chats.

With `platforms.telegram.unauthorized_dm_behavior: pair` a stranger gets an instruction how to ask for access. The bot does not notify the admin. An admin allows the person with `/approve ID` or refuses with `/deny ID`. This approval works until the bot restarts. For permanent access add the id to `allowed_users`.

## Work in topics

Each topic is a separate chat with its own history. You can run several tasks side by side.

To turn topics on in a private chat, open the Mini App of BotFather: My bots → your bot → Bot Settings → Threads Settings → Threaded Mode.

- A normal message outside a topic opens a new topic. The first line becomes its name.
- `/new [NAME]` opens a new topic with a new session.
- `/reset` and `/clear` clear the session in the same topic.
- In a group a topic has one session for all its members. Outside a topic each person has a separate session.
- A reply thread in an ordinary group is not a topic.

## Follow the work

While the agent works, the bot shows its reasoning, tool calls and text in one message and updates it. After 3 minutes it also writes what it does now, for example `⏳ Working — 3 min — running terminal`.

The final answer comes as a new message, so your phone shows a notification. A long answer comes in parts of up to 4096 characters. Links, lists and code keep their format.

`/reasoning` hides or shows the reasoning in this chat.

## Write while the agent works

| You send | Result |
|---|---|
| A normal message | Stops the current turn and starts the next one. The text so far stays. |
| `/queue TEXT` | Waits until the turn ends |
| `/steer TEXT` | Corrects the agent after its next tool call |
| `/btw TEXT` | Asks a separate question without the context of the chat |
| `/stop` | Stops the turn and the background sub-agents, clears the queue |
| `/status`, `/usage`, `/help` | Answers at once |

A normal message does not stop background sub-agents.

## Commands in the chat

Most commands of the terminal also work in Telegram, for example plans, goals and `/undo`. `/help` shows them all. **They run on the computer of the bot**, so some act differently:

| Command | In Telegram |
|---|---|
| `/copy [N]` | Sends the answer as a code block. One tap copies it. |
| `/paste`, `/image PATH` | Takes the picture from the computer of the bot |
| `/cd PATH` | Changes the folder for all chats. With `admin_users`, only an admin can do it. |
| `/export NAME` | Writes the file into `<home>/exports` and sends it to the chat. With `admin_users`, only an admin can do it. |
| `/diff`, `/config` | Sends a file if the output is long |
| `/config set` | Refused. Use `/model`, `/personality` or the config file. |
| `/init [NOTES]` | Queues a task: the agent writes `AGENTS.md` |

You can also send a photo to the bot. A model that can see gets it as a picture.

## Approve dangerous commands

The bot shows a card with the command, the reason and buttons. If nobody answers in 5 minutes, the command does not run. [Permissions and risks](permissions.md) explains each button.

---

[Contents](README.md) · Next: [Telegram: scripts and restarts](telegram-operations.md)
