# Telegram 机器人

本页介绍如何连接你自己的机器人、设定谁可以使用它，以及如何用手机布置任务。

## 设置机器人

1. 在 [@BotFather](https://t.me/BotFather) 中创建机器人，并复制它的令牌。
2. 保存令牌：`hermes-rs auth login telegram`。
3. 把你的数字 Telegram ID 写入 `<home>/config.yaml`：

```yaml
platforms:
  telegram:
    enabled: true
    allowed_users: ["YOUR_TELEGRAM_ID"]
    admin_users: ["YOUR_TELEGRAM_ID"]
    home_channel: "YOUR_TELEGRAM_ID"
```

4. 启动机器人：

```bash
hermes-rs gateway start
```

要让机器人使用另一个模型，请运行 `hermes-rs gateway -m MODEL start`。

`home_channel` 是你的聊天。当你要求代理在 Telegram 中发消息时，它会写到那里。变量 `TELEGRAM_HOME_CHANNEL` 的作用相同。

## 设定谁可以使用机器人

机器人只回应 `allowed_users` 和 `admin_users` 中的用户。这条规则适用于私聊、群组和审批按钮。机器人会丢弃其他人的消息，并把原因写入日志。

**如果不止一人使用机器人，请设置 `admin_users`**。如果不设置，每个获准用户都可以更改所有聊天的工作目录。

设置 `platforms.telegram.unauthorized_dm_behavior: pair` 后，陌生人会收到如何申请访问权限的说明。机器人不会通知管理员。管理员用 `/approve ID` 允许此人，或用 `/deny ID` 拒绝。这种批准在机器人重启之前有效。如需永久访问权限，请把该 ID 加入 `allowed_users`。

## 在话题中工作

每个话题都是一个独立的对话，有自己的历史。你可以同时进行多个任务。

要在私聊中启用话题，请打开 BotFather 的 Mini App：My bots → 你的机器人 → Bot Settings → Threads Settings → Threaded Mode。

- 在话题之外发送普通消息，会打开一个新话题。消息的第一行会成为话题名称。
- `/new [NAME]` 会打开一个新话题，并开始新会话。
- `/reset` 和 `/clear` 会清空同一话题中的会话。
- 在群组中，每个话题只有一个会话，由所有成员共用。在话题之外，每个人都有单独的会话。
- 普通群组中的回复串不是话题。

## 跟踪工作进展

代理工作时，机器人会在一条消息中显示推理过程、工具调用和文本，并不断更新这条消息。3 分钟后，它还会写明当前正在做什么，例如 `⏳ Working — 3 min — running terminal`。

最终回答会作为新消息发送，因此你的手机会显示通知。较长的回答会分段发送，每段最多 4096 个字符。链接、列表和代码会保留格式。

`/reasoning` 可以在当前聊天中隐藏或显示推理过程。

## 在代理工作时发送消息

| 你发送的内容 | 结果 |
|---|---|
| 普通消息 | 停止当前轮次并开始下一个轮次。已有的文本会保留。 |
| `/queue TEXT` | 等到该轮次结束 |
| `/steer TEXT` | 在下一次工具调用之后纠正代理 |
| `/btw TEXT` | 单独提一个问题，不带对话的上下文 |
| `/stop` | 停止该轮次和后台子代理，并清空队列 |
| `/status`、`/usage`、`/help` | 立即回答 |

普通消息不会停止后台子代理。

## 聊天中的命令

终端中的大多数命令在 Telegram 中也可以使用，例如计划、目标和 `/undo`。`/help` 会显示全部命令。**它们在机器人所在的电脑上运行**，因此有些命令的效果不同：

| 命令 | 在 Telegram 中 |
|---|---|
| `/copy [N]` | 以代码块的形式发送回答。点一下即可复制。 |
| `/paste`、`/image PATH` | 从机器人所在的电脑上获取图片 |
| `/cd PATH` | 更改所有聊天的目录。设置了 `admin_users` 时，只有管理员可以执行。 |
| `/export NAME` | 把文件写入 `<home>/exports`，并发送到聊天中。设置了 `admin_users` 时，只有管理员可以执行。 |
| `/diff`、`/config` | 如果输出很长，则发送文件 |
| `/config set` | 会被拒绝。请使用 `/model`、`/personality` 或配置文件。 |
| `/init [NOTES]` | 将一个任务加入队列：由代理编写 `AGENTS.md` |

你也可以向机器人发送照片。能看图的模型会以图片形式收到它。

## 批准危险命令

机器人会显示一张卡片，上面有命令、原因和按钮。如果 5 分钟内无人回应，命令就不会运行。每个按钮的说明见[权限与风险](permissions.md)。

---

[目录](README.md) · 下一页：[Telegram：脚本与重启](telegram-operations.md)
