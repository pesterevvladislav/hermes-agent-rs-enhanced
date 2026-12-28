# 集成

本页介绍如何把 Hermes 与其他程序连接起来：通过 HTTP、MCP、编辑器、即时通讯软件或你自己的脚本。

## 启动 HTTP API

```bash
hermes-rs serve                         # API、网关和定时任务
hermes-rs serve --no-gateway            # API 和定时任务
hermes-rs serve --no-gateway --no-cron  # 仅 API
```

服务器监听 `127.0.0.1:3000`。`--host` 和 `--port` 用于更改地址。如果使用其他主机地址，就需要在 `HERMES_HTTP_API_KEY` 中设置密钥，否则服务器不会启动。客户端以 `Authorization: Bearer KEY` 的形式发送该密钥。

[网页面板和客户端应用](development.md#客户端应用)使用这个 API。

## 通过 MCP 连接工具

把服务器添加到 `config.yaml`：

```yaml
mcp_servers:
  local:
    command: my-mcp-server
  remote:
    url: https://example.com/mcp
```

`/mcp` 显示服务器及其工具。`/reload_mcp` 会重新读取设置。

`hermes-rs mcp serve` 的作用相反：它把 Hermes 的工具提供给其他程序。

## 连接编辑器

`hermes-rs acp start` 会启动 [Agent Client Protocol](https://agentclientprotocol.com)，供支持该协议的编辑器使用。

## 选择命令的运行位置

默认情况下，代理的命令在你的电脑上运行。你可以把它们移到其他地方：

```yaml
terminal:
  backend: docker
  timeout: 120
```

`backend` 可以是 `local`、`docker`、`ssh`、`daytona`、`modal` 或 `singularity`。`timeout` 以秒为单位。

## 在事件发生时运行你自己的脚本

Hermes 可以在以下时刻启动你的命令：向模型发送请求之前、工具调用之前和之后、会话开始时，以及收到你的消息时：

```yaml
hooks:
  pre_llm_call:
    - command: "/home/user/bin/add-context"
```

`pre_llm_call` 每个轮次运行一次，对子代理也是如此，但不适用于后台审查。脚本以 JSON 作答：

| 答复 | 结果 |
|---|---|
| `{"context": "TEXT"}` | 把文本添加到消息中 |
| `{"decision": "block", "reason": "TEXT"}` | 停止该轮次并显示原因 |

## 连接其他即时通讯软件

程序提供以下适配器：Telegram、Discord、Slack、WhatsApp、Signal、Matrix、Mattermost、钉钉（DingTalk）、飞书（Feishu）、企业微信（WeCom）、微信（Weixin）、QQ、BlueBubbles、电子邮件、短信和 Home Assistant。`hermes-rs gateway setup` 会帮助你配置它们。本指南只详细介绍 [Telegram](telegram.md)。

## 连接记忆服务

`hermes-rs memory setup` 用于连接以下服务之一：Byterover、Hindsight、Holographic、Honcho、Mem0、OpenViking、RetainDB 或 Supermemory。

---

[目录](README.md) · 下一页：[开发](development.md)
