# Telegram: scripts and restarts

This page is for the person who runs the bot. It shows how to send messages from a script, link a topic to a terminal chat and restart the bot without lost work.

## Send a message from a script

```bash
hermes-rs send --to telegram:CHAT_ID "Build finished"
hermes-rs send --to telegram:CHAT_ID:THREAD_ID "Build finished"
hermes-rs send --to telegram:CHAT_ID --new-topic "Build" "Build started"
```

`--new-topic` creates a topic in a private chat and prints its address, also with `-q`, which hides the success message. The bot needs Threaded Mode for this. The command also reads the text from stdin.

The agent does not need this command. It sends messages with its tool `send_message`.

The text is Markdown. `platforms.telegram.parse_markdown: false` sends plain text. This setting also applies to the answers of the bot.

## Where the token comes from

Hermes looks for the token in this order:

1. `TELEGRAM_BOT_TOKEN` in the environment;
2. `TELEGRAM_BOT_TOKEN` in `<home>/.env`;
3. `platforms.telegram.token` in `config.yaml`.

`platforms.telegram.base_url: http://HOST:PORT` sends the requests to your own Bot API server.

## Continue a terminal chat in Telegram

When a terminal chat writes to a topic, this topic becomes the topic of the chat.

- Your message in the topic comes to the open terminal as input and interrupts the current turn.
- A reply to a message of a sub-agent goes to that sub-agent.
- If the terminal is closed, the bot runs the turn in the folder of the chat and answers in the topic.
- A text from Telegram never approves a dangerous command of the terminal.

| Setting in `platforms.telegram` | Result |
|---|---|
| `autostart: false` | The terminal does not start the bot |
| `report_turns: true` | The answer of each terminal turn also goes to the topic |

The agent reads its topic with the tool `read_topic`.

## Restart the bot without lost work

```bash
hermes-rs gateway restart --detach
```

A separate process waits until all turns, sub-agents, background tasks and scheduled jobs end. The wait has no time limit, and the bot continues to answer. Then the new bot starts with the same arguments, folder and environment.

Hermes watches the new bot for 15 seconds. If it does not start, the previous program starts again from `<home>/backup/hermes-gateway-prev`. The log is `<home>/logs/gateway-restart.log`.

To start another build, add `--binary PATH`.

`gateway restart` without `--detach` stops the work at once and starts the bot in this terminal. Running sub-agents are lost.

## What stays after a restart

- Chats and their settings stay in `<home>/gateway/sessions`.
- A turn that the restart cut continues if the last activity in its chat was less than 1 hour ago.
- The mode `/yolo` is off after a restart.
- `gateway restart` answers the messages that came during the restart. `gateway start` does not answer messages that came while the bot was off.

## If Telegram limits the requests

When Telegram answers with error 429, `send` prints the wait time, waits and tries again. It waits 3 times at most. If Telegram asks for more than 300 seconds, the command fails at once.

`hermes-rs -v send …` shows each request without the text and without the token. For the bot, set `RUST_LOG=hermes_gateway=debug`.

If the terminal started the bot, its log is `<home>/logs/gateway-autostart.log`.

---

[Contents](README.md) · Next: [Permissions and risks](permissions.md)
