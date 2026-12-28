# 整合

本頁說明如何把 Hermes 連接到其他程式：透過 HTTP、MCP、編輯器、通訊軟體或你自己的腳本。

## 啟動 HTTP API

```bash
hermes-rs serve                         # API、閘道和排程
hermes-rs serve --no-gateway            # API 和排程
hermes-rs serve --no-gateway --no-cron  # 只有 API
```

伺服器在 `127.0.0.1:3000` 上接聽。`--host` 和 `--port` 可以變更位址。使用其他主機時，必須在 `HERMES_HTTP_API_KEY` 中設定金鑰，否則伺服器不會啟動。用戶端以 `Authorization: Bearer KEY` 傳送這個金鑰。

[網頁面板和用戶端應用程式](development.md#用戶端應用程式)使用這個 API。

## 透過 MCP 連接工具

把伺服器加入 `config.yaml`：

```yaml
mcp_servers:
  local:
    command: my-mcp-server
  remote:
    url: https://example.com/mcp
```

`/mcp` 顯示伺服器及其工具。`/reload_mcp` 會重新讀取設定。

`hermes-rs mcp serve` 的作用相反：它把 Hermes 的工具提供給其他程式。

## 連接編輯器

`hermes-rs acp start` 會啟動 [Agent Client Protocol](https://agentclientprotocol.com)，供支援它的編輯器使用。

## 選擇指令的執行位置

預設情況下，代理的指令在你的電腦上執行。你可以把它們移到其他地方：

```yaml
terminal:
  backend: docker
  timeout: 120
```

`backend` 可以是 `local`、`docker`、`ssh`、`daytona`、`modal` 或 `singularity`。`timeout` 以秒為單位。

## 在事件發生時執行你的腳本

Hermes 可以在這些時候啟動你的指令：向模型傳送請求之前、工具呼叫之前和之後、工作階段開始時，以及收到你的訊息時：

```yaml
hooks:
  pre_llm_call:
    - command: "/home/user/bin/add-context"
```

`pre_llm_call` 每個回合執行一次，子代理也一樣，但背景審查不會執行它。腳本以 JSON 回答：

| 回答 | 結果 |
|---|---|
| `{"context": "TEXT"}` | 把文字加入訊息 |
| `{"decision": "block", "reason": "TEXT"}` | 停止回合並顯示原因 |

## 連接其他通訊軟體

程式提供 Telegram、Discord、Slack、WhatsApp、Signal、Matrix、Mattermost、DingTalk、Feishu、WeCom、Weixin、QQ、BlueBubbles、電子郵件、簡訊和 Home Assistant 的轉接器。`hermes-rs gateway setup` 會協助你設定它們。本指南只詳細說明 [Telegram](telegram.md)。

## 連接記憶服務

`hermes-rs memory setup` 會連接以下其中一項服務：Byterover、Hindsight、Holographic、Honcho、Mem0、OpenViking、RetainDB 或 Supermemory。

---

[目錄](README.md) · 下一頁：[開發](development.md)
