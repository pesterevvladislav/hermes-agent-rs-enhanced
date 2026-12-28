# Integrations

This page shows how to connect Hermes to other programs: through HTTP, MCP, an editor, messengers or your own scripts.

## Start the HTTP API

```bash
hermes-rs serve                         # API, gateway and schedule
hermes-rs serve --no-gateway            # API and schedule
hermes-rs serve --no-gateway --no-cron  # API only
```

The server listens on `127.0.0.1:3000`. `--host` and `--port` change the address. Another host needs a key in `HERMES_HTTP_API_KEY`, else the server does not start. The clients send this key as `Authorization: Bearer KEY`.

The [web panel and the client apps](development.md#client-apps) use this API.

## Connect tools through MCP

Add the server to `config.yaml`:

```yaml
mcp_servers:
  local:
    command: my-mcp-server
  remote:
    url: https://example.com/mcp
```

`/mcp` shows the servers and their tools. `/reload_mcp` reads the settings again.

`hermes-rs mcp serve` does the opposite: it gives the tools of Hermes to other programs.

## Connect an editor

`hermes-rs acp start` starts the [Agent Client Protocol](https://agentclientprotocol.com) for editors that support it.

## Choose where commands run

By default the commands of the agent run on your computer. You can move them to another place:

```yaml
terminal:
  backend: docker
  timeout: 120
```

`backend` can be `local`, `docker`, `ssh`, `daytona`, `modal` or `singularity`. `timeout` is in seconds.

## Run your own script on an event

Hermes can start your command before a request to the model, before and after a tool call, at the start of a session and on your message:

```yaml
hooks:
  pre_llm_call:
    - command: "/home/user/bin/add-context"
```

`pre_llm_call` runs once per turn, also for sub-agents, but not for background reviews. The script answers with JSON:

| Answer | Result |
|---|---|
| `{"context": "TEXT"}` | Adds the text to the message |
| `{"decision": "block", "reason": "TEXT"}` | Stops the turn and shows the reason |

## Connect other messengers

The program has adapters for Telegram, Discord, Slack, WhatsApp, Signal, Matrix, Mattermost, DingTalk, Feishu, WeCom, Weixin, QQ, BlueBubbles, email, SMS and Home Assistant. `hermes-rs gateway setup` helps you to configure them. This guide describes in detail only [Telegram](telegram.md).

## Connect a memory service

`hermes-rs memory setup` connects one of these services: Byterover, Hindsight, Holographic, Honcho, Mem0, OpenViking, RetainDB or Supermemory.

---

[Contents](README.md) · Next: [Development](development.md)
