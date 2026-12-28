# Telegram：脚本与重启

本页面向运行机器人的人，介绍如何从脚本发送消息、把话题与终端对话关联，以及在不丢失工作的情况下重启机器人。

## 从脚本发送消息

```bash
hermes-rs send --to telegram:CHAT_ID "Build finished"
hermes-rs send --to telegram:CHAT_ID:THREAD_ID "Build finished"
hermes-rs send --to telegram:CHAT_ID --new-topic "Build" "Build started"
```

`--new-topic` 会在私聊中创建一个话题，并输出它的地址。`-q` 会隐藏成功消息，但地址仍会输出。为此，机器人需要启用 Threaded Mode。该命令也可以从 stdin 读取文本。

代理不需要这个命令。它用自己的工具 `send_message` 发送消息。

文本采用 Markdown 格式。`platforms.telegram.parse_markdown: false` 会发送纯文本。这项设置也适用于机器人的回答。

## 令牌的来源

Hermes 按以下顺序查找令牌：

1. 环境变量中的 `TELEGRAM_BOT_TOKEN`；
2. `<home>/.env` 中的 `TELEGRAM_BOT_TOKEN`；
3. `config.yaml` 中的 `platforms.telegram.token`。

`platforms.telegram.base_url: http://HOST:PORT` 会把请求发送到你自己的 Bot API 服务器。

## 在 Telegram 中继续终端对话

当终端对话向某个话题发送消息时，这个话题就成为该对话的话题。

- 你在话题中发送的消息会作为输入进入已打开的终端，并中断当前轮次。
- 如果你回复的是某个子代理的消息，回复会发给该子代理。
- 如果终端已关闭，机器人会在该对话的目录中运行这个轮次，并在话题中回答。
- 来自 Telegram 的文本绝不会批准终端的危险命令。

| `platforms.telegram` 中的设置 | 结果 |
|---|---|
| `autostart: false` | 终端不启动机器人 |
| `report_turns: true` | 终端每个轮次的回答也会发送到话题 |

代理用工具 `read_topic` 读取自己的话题。

## 重启机器人而不丢失工作

```bash
hermes-rs gateway restart --detach
```

一个单独的进程会等待所有轮次、子代理、后台任务和定时任务结束。等待没有时间限制，在此期间机器人会继续回答。然后，新的机器人会以相同的参数、目录和环境启动。

Hermes 会观察新机器人 15 秒。如果它没有启动，之前的程序会从 `<home>/backup/hermes-gateway-prev` 重新启动。日志是 `<home>/logs/gateway-restart.log`。

要启动另一个构建版本，请加上 `--binary PATH`。

不带 `--detach` 的 `gateway restart` 会立即停止工作，并在当前终端中启动机器人。正在运行的子代理会丢失。

## 重启后保留什么

- 对话及其设置保留在 `<home>/gateway/sessions` 中。
- 如果某个轮次被重启中断，而它所在聊天的最后一次活动距今不到 1 小时，该轮次就会继续。
- 重启后，`/yolo` 模式处于关闭状态。
- `gateway restart` 会回答重启期间收到的消息。`gateway start` 不会回答机器人关闭期间收到的消息。

## 如果 Telegram 限制请求

当 Telegram 返回错误 429 时，`send` 会输出等待时间，等待后重试。它最多等待 3 次。如果 Telegram 要求等待超过 300 秒，命令会立即失败。

`hermes-rs -v send …` 会显示每个请求，但不显示文本，也不显示令牌。对于机器人，请设置 `RUST_LOG=hermes_gateway=debug`。

如果机器人是由终端启动的，它的日志是 `<home>/logs/gateway-autostart.log`。

---

[目录](README.md) · 下一页：[权限与风险](permissions.md)
