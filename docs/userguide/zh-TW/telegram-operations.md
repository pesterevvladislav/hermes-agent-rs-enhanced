# Telegram：腳本與重新啟動

本頁適合負責維運機器人的人。內容包括如何從腳本傳送訊息、把主題連結到終端機對話，以及在不遺失工作的情況下重新啟動機器人。

## 從腳本傳送訊息

```bash
hermes-rs send --to telegram:CHAT_ID "Build finished"
hermes-rs send --to telegram:CHAT_ID:THREAD_ID "Build finished"
hermes-rs send --to telegram:CHAT_ID --new-topic "Build" "Build started"
```

`--new-topic` 會在私人聊天中建立主題並印出它的位址。`-q` 會隱藏成功訊息，但仍會印出位址。機器人必須開啟 Threaded Mode 才能這麼做。這個指令也能從 stdin 讀取文字。

代理不需要這個指令。它用自己的工具 `send_message` 傳送訊息。

文字採用 Markdown。`platforms.telegram.parse_markdown: false` 會傳送純文字。這項設定也適用於機器人的回答。

## 權杖的來源

Hermes 依照以下順序尋找權杖：

1. 環境中的 `TELEGRAM_BOT_TOKEN`；
2. `<home>/.env` 中的 `TELEGRAM_BOT_TOKEN`；
3. `config.yaml` 中的 `platforms.telegram.token`。

`platforms.telegram.base_url: http://HOST:PORT` 會把請求傳送到你自己的 Bot API 伺服器。

## 在 Telegram 中繼續終端機對話

當終端機對話在某個主題中傳送訊息時，這個主題就會成為該對話的主題。

- 你在主題中的訊息會成為開啟中終端機的輸入，並中斷目前的回合。
- 回覆子代理的訊息時，回覆會傳給該子代理。
- 如果終端機已關閉，機器人會在對話的資料夾中執行回合，並在主題中回答。
- 來自 Telegram 的文字絕對不會核准終端機的危險指令。

| `platforms.telegram` 中的設定 | 結果 |
|---|---|
| `autostart: false` | 終端機不會啟動機器人 |
| `report_turns: true` | 終端機每個回合的回答也會傳送到主題 |

代理用工具 `read_topic` 讀取自己的主題。

## 重新啟動機器人而不遺失工作

```bash
hermes-rs gateway restart --detach
```

獨立的處理程序會等待所有回合、子代理、背景任務和排程工作結束。等待沒有時間限制，機器人會繼續回答。之後，新的機器人會以相同的引數、資料夾和環境啟動。

Hermes 會觀察新的機器人 15 秒。如果它沒有啟動，就會從 `<home>/backup/hermes-gateway-prev` 重新啟動先前的程式。記錄檔是 `<home>/logs/gateway-restart.log`。

如果要啟動其他建置版本，請加上 `--binary PATH`。

不加 `--detach` 的 `gateway restart` 會立即停止工作，並在這個終端機中啟動機器人。執行中的子代理會遺失。

## 重新啟動後保留的內容

- 對話及其設定會保留在 `<home>/gateway/sessions`。
- 被重新啟動中斷的回合，如果其對話的最後一次活動距今不到 1 小時，就會繼續。
- 重新啟動後，`/yolo` 模式會關閉。
- `gateway restart` 會回答重新啟動期間收到的訊息。`gateway start` 不會回答機器人關閉期間收到的訊息。

## Telegram 限制請求時

當 Telegram 傳回錯誤 429 時，`send` 會印出等待時間，等待後再試一次。它最多等待 3 次。如果 Telegram 要求等待超過 300 秒，指令會立即失敗。

`hermes-rs -v send …` 會顯示每個請求，但不含文字和權杖。如果要查看機器人的請求，請設定 `RUST_LOG=hermes_gateway=debug`。

如果機器人是由終端機啟動的，它的記錄檔是 `<home>/logs/gateway-autostart.log`。

---

[目錄](README.md) · 下一頁：[權限與風險](permissions.md)
