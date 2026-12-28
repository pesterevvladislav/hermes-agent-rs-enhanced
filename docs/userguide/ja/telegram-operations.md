# Telegram：スクリプトと再起動

このページは、ボットを運用する人向けです。スクリプトからのメッセージ送信、トピックとターミナルのチャットの連携、作業を失わずにボットを再起動する方法を説明します。

## スクリプトからのメッセージ送信

```bash
hermes-rs send --to telegram:CHAT_ID "Build finished"
hermes-rs send --to telegram:CHAT_ID:THREAD_ID "Build finished"
hermes-rs send --to telegram:CHAT_ID --new-topic "Build" "Build started"
```

`--new-topic`は、個人チャットにトピックを作成し、そのアドレスを出力します。アドレスは、成功メッセージを表示しない`-q`を付けても出力されます。この機能を使うには、ボットのThreaded Modeが必要です。このコマンドは、標準入力からもテキストを読み込みます。

エージェントにこのコマンドは必要ありません。エージェントは、ツール`send_message`でメッセージを送ります。

テキストはMarkdownです。`platforms.telegram.parse_markdown: false`を設定すると、プレーンテキストで送信されます。この設定は、ボットの回答にも適用されます。

## トークンの取得元

Hermesは、次の順にトークンを探します。

1. 環境変数の`TELEGRAM_BOT_TOKEN`
2. `<home>/.env`の`TELEGRAM_BOT_TOKEN`
3. `config.yaml`の`platforms.telegram.token`

`platforms.telegram.base_url: http://HOST:PORT`を設定すると、リクエストは自分のBot APIサーバーに送信されます。

## ターミナルのチャットをTelegramで続ける

ターミナルのチャットがトピックに書き込むと、そのトピックがチャットのトピックになります。

- トピックに送ったメッセージは、開いているターミナルに入力として届き、現在のターンを中断します。
- サブエージェントのメッセージへの返信は、そのサブエージェントに届きます。
- ターミナルが閉じている場合は、ボットがチャットのフォルダーでターンを実行し、トピックで回答します。
- Telegramから送ったテキストで、ターミナルの危険なコマンドが承認されることは決してありません。

| `platforms.telegram`の設定 | 結果 |
|---|---|
| `autostart: false` | ターミナルがボットを起動しない |
| `report_turns: true` | ターミナルの各ターンの回答をトピックにも送信 |

エージェントは、ツール`read_topic`で自分のトピックを読みます。

## 作業を失わないボットの再起動

```bash
hermes-rs gateway restart --detach
```

別のプロセスが、すべてのターン、サブエージェント、バックグラウンドタスク、スケジュールタスクの終了を待ちます。待ち時間に制限はなく、その間もボットは応答を続けます。その後、新しいボットが同じ引数、フォルダー、環境で起動します。

Hermesは、新しいボットを15秒間監視します。起動しない場合は、以前のプログラムが`<home>/backup/hermes-gateway-prev`から再び起動します。ログは`<home>/logs/gateway-restart.log`です。

別のビルドを起動するには、`--binary PATH`を追加します。

`--detach`を付けずに`gateway restart`を実行すると、作業がすぐに停止し、ボットがこのターミナルで起動します。実行中のサブエージェントは失われます。

## 再起動後に残るもの

- チャットとその設定は、`<home>/gateway/sessions`に残ります。
- 再起動で中断されたターンは、そのチャットの最後の活動から1時間未満であれば続行します。
- `/yolo`モードは、再起動後には無効になります。
- `gateway restart`では、再起動中に届いたメッセージにも回答します。`gateway start`では、ボットの停止中に届いたメッセージには回答しません。

## Telegramがリクエストを制限した場合

Telegramがエラー429を返すと、`send`は待ち時間を表示し、待機してから再試行します。待機は最大3回です。Telegramが300秒を超える待機を求めた場合、コマンドはすぐに失敗します。

`hermes-rs -v send …`は、各リクエストを、テキストとトークンを除いて表示します。ボットの場合は、`RUST_LOG=hermes_gateway=debug`を設定してください。

ターミナルがボットを起動した場合、ログは`<home>/logs/gateway-autostart.log`です。

---

[目次](README.md) · 次：[権限とリスク](permissions.md)
