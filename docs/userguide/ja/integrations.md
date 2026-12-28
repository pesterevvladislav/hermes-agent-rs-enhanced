# 外部連携

このページでは、Hermesをほかのプログラムに接続する方法を説明します。HTTP、MCP、エディター、メッセンジャー、自作のスクリプトを使えます。

## HTTP APIの起動

```bash
hermes-rs serve                         # API、ゲートウェイ、スケジュール
hermes-rs serve --no-gateway            # APIとスケジュール
hermes-rs serve --no-gateway --no-cron  # APIのみ
```

サーバーは`127.0.0.1:3000`で待ち受けます。アドレスは`--host`と`--port`で変更できます。別のホストを指定する場合は、`HERMES_HTTP_API_KEY`にキーが必要です。キーがないと、サーバーは起動しません。クライアントは、このキーを`Authorization: Bearer KEY`として送信します。

[Webパネルとクライアントアプリ](development.md#クライアントアプリ)は、このAPIを使います。

## MCPによるツールの接続

`config.yaml`にサーバーを追加します。

```yaml
mcp_servers:
  local:
    command: my-mcp-server
  remote:
    url: https://example.com/mcp
```

`/mcp`は、サーバーとそのツールを表示します。`/reload_mcp`は、設定を再読み込みします。

`hermes-rs mcp serve`はその逆で、Hermesのツールをほかのプログラムに提供します。

## エディターの接続

`hermes-rs acp start`は、対応するエディター向けに[Agent Client Protocol](https://agentclientprotocol.com)を起動します。

## コマンドの実行場所の選択

既定では、エージェントのコマンドはお使いのコンピューターで実行されます。別の場所に変更することもできます。

```yaml
terminal:
  backend: docker
  timeout: 120
```

`backend`には、`local`、`docker`、`ssh`、`daytona`、`modal`、`singularity`のいずれかを指定します。`timeout`の単位は秒です。

## イベント発生時の自作スクリプトの実行

Hermesは、モデルへのリクエストの前、ツール呼び出しの前後、セッションの開始時、メッセージの受信時に、指定したコマンドを起動できます。

```yaml
hooks:
  pre_llm_call:
    - command: "/home/user/bin/add-context"
```

`pre_llm_call`は、1ターンにつき1回実行されます。サブエージェントでも実行されますが、バックグラウンドのレビューでは実行されません。スクリプトはJSONで応答します。

| 応答 | 結果 |
|---|---|
| `{"context": "TEXT"}` | メッセージにテキストを追加 |
| `{"decision": "block", "reason": "TEXT"}` | ターンを停止し、理由を表示 |

## ほかのメッセンジャーの接続

Telegram、Discord、Slack、WhatsApp、Signal、Matrix、Mattermost、DingTalk、Feishu、WeCom、Weixin、QQ、BlueBubbles、メール、SMS、Home Assistantのアダプターがあります。設定には`hermes-rs gateway setup`が役立ちます。このガイドで詳しく説明するのは、[Telegram](telegram.md)だけです。

## メモリサービスの接続

`hermes-rs memory setup`は、Byterover、Hindsight、Holographic、Honcho、Mem0、OpenViking、RetainDB、Supermemoryのいずれかのサービスに接続します。

---

[目次](README.md) · 次：[開発](development.md)
