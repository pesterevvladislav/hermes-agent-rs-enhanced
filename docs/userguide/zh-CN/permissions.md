# 权限与风险

Hermes 会在你的电脑上运行命令。本页说明它在什么情况下会先询问你、每个按钮会放行什么，以及仍然存在哪些风险。

## Hermes 何时询问

运行危险命令之前，Hermes 会显示该命令和原因。在 Telegram 中，询问会等待 5 分钟，超时后命令会被拒绝。`approval.timeout` 设定这段时间，单位是秒。在终端中，询问没有时间限制。

子代理、定时任务、`chat -q` 和 API 无法询问。在这些场合，危险命令只有被某条“Always Allow”规则涵盖时才会运行。

> **这不是沙箱**。Hermes 会把命令与一份匹配模式列表进行比较。不符合任何模式的命令会不经询问直接运行。要隔离代理，请在容器中或以单独的用户身份运行它。

## 每个选项放行什么

| 选项 | 放行的内容 | 有效期 |
|---|---|---|
| Allow Session | 仅限这一条完全相同的命令 | 在 Telegram 中，直到 `/new`；在终端中，直到你关闭程序 |
| Always Allow | 在此目录中，开头相同的所有命令 | 永久，重启后也有效 |
| `/yolo` | 除被禁止的命令外，所有命令都不再询问 | 在 Telegram 中，直到 `/new` 或重启；在终端中，直到你关闭程序 |

## Always Allow 的工作方式

规则由目录和命令的开头组成。卡片会显示 Hermes 将记住的内容，例如 `Always Allow: rm in /home/user/work/x`。

| 你的命令 | Hermes 记住的内容 |
|---|---|
| `git push origin main` | `git push` |
| `docker logs web` | `docker logs` |
| `rm -rf /tmp/build` | `rm` |

- 规则只在此目录中有效，在它的子目录中无效。
- Hermes 按完整的单词比较：`rm` 会放行 `rm x`，但不会放行 `rmdir x`。
- 如果一行中有多条命令，每条命令都需要有规则。
- 如果一行中含有重定向（`>`）或命令替换（`$(…)`），Hermes 每次都会询问。
- `execute_code` 的脚本不能获得永久规则。
- 子代理、定时任务、`chat -q` 和 API 使用同样的规则。

## 撤销规则

规则保存在 `<home>/approval_allow.yaml` 中。要撤销某条规则，请删除它所在的行。

`approval.allow_permanent: false` 会移除“Always Allow”按钮。文件中的规则仍然有效。

## 禁止命令

在 `config.yaml` 的 `approval.deny` 中添加匹配模式。`*` 代表任意文本，`?` 代表一个字符：

```yaml
approval:
  deny:
    - "git push --force*"
```

这些规则和内置的禁令优先于“Always Allow”和 `/yolo`。

## 已知风险

1. **对包装命令使用“Always Allow”，放行的范围非常大**。`bash -c '…'` 会保存为 `bash`，`sudo -n …` 会保存为 `sudo`，`env A=1 …` 会保存为 `env`，`timeout 60 …` 会保存为 `timeout 60`。此后，在该目录中，以此开头的每条命令都会不经询问直接运行。按下按钮之前，请先看清卡片。
2. **如果没有设置 `admin_users`，机器人的每个获准用户都可以把它切换到任意目录**。`/cd PATH` 会更改所有聊天的目录。如果不止一人使用机器人，请设置 `admin_users`。
3. **日志中含有密码**。`<home>/logs/hermes.log` 会原样保存命令及其输出。
4. **Python 版 Hermes 的 `MEDIA:/path` 行不起作用**。这样的行仍然只是文本。代理用 `send_message` 发送文件。

如果技能防护拒绝了某个技能，Hermes 会把拒绝记录写入 `<home>/failed-guards`，并隐藏其中的机密信息。`HERMES_REFUSAL_DIR` 可以指定另一个目录。

---

[目录](README.md) · 下一页：[信誉与教训](honor.md)
