# Terminal

This page shows how to work in the terminal chat: type a message, attach files, read the screen and correct the agent while it works.

## Find a file with @

Type `@` and a part of the path. Hermes searches the whole folder tree in the background and shows the matches at once.

The search skips files from `.gitignore`. Set `display.respect_gitignore: false` to see them too. To find a hidden file, start with a dot, for example `@.gitignore`.

## Attach a picture

| Action | Result |
|---|---|
| Ctrl+V or `/paste` | Attaches the picture from the clipboard |
| `/image PATH` | Attaches a picture file |
| Drop a picture into the window | Attaches this picture |

Hermes accepts PNG, JPEG, GIF and WebP. It makes a large picture smaller and keeps a copy in `<home>/images`.

The picture appears in the input as `[Image #1]`. One Backspace removes the whole mark, and the picture is not sent. A long pasted text works the same way.

If the model cannot see pictures, Hermes uses the tool `vision_analyze`. Without this tool your message stays in the input, and Hermes tells you why.

## Follow the work

Reasoning, text and tool calls appear in the order in which they happen. Each tool call is one row:

```text
💻 $ cargo test  12.4s
```

A failed call starts with a red `✗` and ends with the reason, for example `[exit 1]`. The final answer stands under the header `☤ Hermes`.

| To do this | Use |
|---|---|
| Open the output of the last call | Enter on an empty input during the work |
| Hide or show reasoning | `/reasoning` |
| Hide reasoning from the start | `display.show_reasoning: false` |
| Hide or show the tool rows | `/verbose` |
| Replace the emoji with dots | `display.tool_icons: false` |
| Use the full-screen mode | `hermes-rs --fullscreen` |

## Read the status row

The row under the input shows the model, the context size and these signs:

| Sign | Meaning |
|---|---|
| `◎` | Part of the prompt that came from the cache |
| `●` or `○ cold` | The prompt cache is alive (with the minutes left) or has ended |
| `◷` | Mean request time |
| `↑` | Speed |
| `⏲` | Length of the last turn |
| `✓` | Time since the last answer |

The row also shows the age of the chat, the folder and the Git branch. A narrow window shows fewer items.

## Write while the agent works

A message that you send during the work goes into a queue.

| Key | Result |
|---|---|
| Enter | Puts the message at the end of the queue. The current turn continues. |
| ↑ on an empty input | Opens a queued message for editing. Enter puts it back at the front. |
| Ctrl+X, then Ctrl+S | Sends the queue now. If a normal message waits, the current turn stops. |
| Ctrl+Enter | Does the same in a terminal with the kitty keyboard protocol |
| Ctrl+X on a queued message | Deletes it. Ctrl+S right after that sends the deleted text first. |
| Esc after Ctrl+X | Cancels the wait for the second key |

Hermes joins normal messages into one request, up to the first `/command` or `!` line. Commands run one by one.

The queue header shows which keys work in your terminal. If Ctrl+Enter acts as Enter, use Ctrl+X, then Ctrl+S. In WezTerm, set `enable_kitty_keyboard = true` in `wezterm.lua`.

To correct the agent without a stop, type `/steer TEXT`. The agent reads the text after its next tool call.

## Stop the work

| Command | What stops |
|---|---|
| Ctrl+C | The current turn. Background sub-agents continue. |
| `/stop` | The current turn and all background sub-agents |

Hermes ends the request to the model and asks the running command to stop. After 2 seconds it ends the command by force. The finished part of the answer stays in the chat.

## Restart the program

`/restart` starts Hermes again in the same terminal and opens the same chat. Use it after a new build. The model, the goal, the queue and the background sub-agents continue.

- During a turn `/restart` stops the turn first. The agent gets a note to check the call that was cut.
- A background command of the `terminal` tool stays alive. A process whose output Hermes reads stops, and the agent gets a note about it.
- Queued lines that start with `/` or `!` are only shown, not run.
- If the program file is missing, Hermes refuses the restart and nothing stops.

---

[Contents](README.md) · Next: [Sessions and history](sessions.md)
