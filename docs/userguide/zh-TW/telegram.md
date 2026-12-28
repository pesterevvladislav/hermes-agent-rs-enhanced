# Telegram 機器人

本頁說明如何連接你自己的機器人、決定誰能使用它，以及用手機交付任務。

## 設定機器人

1. 在 [@BotFather](https://t.me/BotFather) 中建立機器人，並複製它的權杖。
2. 儲存權杖：`hermes-rs auth login telegram`。
3. 把你的數字 Telegram ID 加入 `<home>/config.yaml`：

```yaml
platforms:
  telegram:
    enabled: true
    allowed_users: ["YOUR_TELEGRAM_ID"]
    admin_users: ["YOUR_TELEGRAM_ID"]
    home_channel: "YOUR_TELEGRAM_ID"
```

4. 啟動機器人：

```bash
hermes-rs gateway start
```

如果要用其他模型執行機器人，請使用 `hermes-rs gateway -m MODEL start`。

`home_channel` 是你的聊天室。當你要求代理在 Telegram 中傳送訊息時，它會傳到這裡。變數 `TELEGRAM_HOME_CHANNEL` 的作用相同。

## 決定誰能使用機器人

機器人只回答 `allowed_users` 和 `admin_users` 中的使用者。這項規則適用於私人聊天、群組和核准按鈕。機器人會捨棄其他人的訊息，並把原因寫入記錄檔。

**如果有多人使用機器人，請設定 `admin_users`。** 沒有這項設定時，每個獲准的使用者都能變更所有對話的工作資料夾。

設定 `platforms.telegram.unauthorized_dm_behavior: pair` 時，陌生人會收到如何申請存取權的說明。機器人不會通知管理員。管理員用 `/approve ID` 允許對方，或用 `/deny ID` 拒絕。這項核准在機器人重新啟動之前有效。如果要給予永久存取權，請把 ID 加入 `allowed_users`。

## 在主題中工作

每個主題都是獨立的對話，有自己的歷史記錄。你可以同時進行多個任務。

如果要在私人聊天中開啟主題功能，請開啟 BotFather 的 Mini App：My bots → 你的機器人 → Bot Settings → Threads Settings → Threaded Mode。

- 在主題之外傳送一般訊息，會開啟新主題。第一行會成為主題的名稱。
- `/new [NAME]` 會開啟新主題和新的工作階段。
- `/reset` 和 `/clear` 會清除同一個主題中的工作階段。
- 在群組中，每個主題只有一個工作階段，由所有成員共用。在主題之外，每個人都有獨立的工作階段。
- 一般群組中的回覆串不是主題。

## 追蹤工作進度

代理工作時，機器人會在同一則訊息中顯示推理過程、工具呼叫和文字，並持續更新。3 分鐘後，它還會寫出目前正在做的事，例如 `⏳ Working — 3 min — running terminal`。

最終回答會以新訊息傳送，所以你的手機會顯示通知。較長的回答會分段傳送，每段最多 4096 個字元。連結、清單和程式碼會保留格式。

`/reasoning` 會隱藏或顯示這個對話中的推理過程。

## 在代理工作時傳送訊息

| 你傳送的內容 | 結果 |
|---|---|
| 一般訊息 | 停止目前的回合，並開始下一個回合。目前為止的文字會保留。 |
| `/queue TEXT` | 等到回合結束 |
| `/steer TEXT` | 在代理的下一次工具呼叫之後糾正它 |
| `/btw TEXT` | 另外問一個問題，不帶入對話的上下文 |
| `/stop` | 停止回合和背景子代理，並清空佇列 |
| `/status`、`/usage`、`/help` | 立即回答 |

一般訊息不會停止背景子代理。

## 對話中的指令

終端機的大多數指令在 Telegram 中也能使用，例如計畫、目標和 `/undo`。`/help` 會顯示所有指令。**這些指令在機器人所在的電腦上執行**，所以有些指令的行為不同：

| 指令 | 在 Telegram 中 |
|---|---|
| `/copy [N]` | 以程式碼區塊傳送回答。點一下就能複製。 |
| `/paste`、`/image PATH` | 從機器人所在的電腦取得圖片 |
| `/cd PATH` | 變更所有對話的資料夾。設定 `admin_users` 後，只有管理員能執行。 |
| `/export NAME` | 把檔案寫入 `<home>/exports`，並傳送到聊天室。設定 `admin_users` 後，只有管理員能執行。 |
| `/diff`、`/config` | 輸出較長時，會傳送檔案 |
| `/config set` | 會遭到拒絕。請使用 `/model`、`/personality` 或組態檔。 |
| `/init [NOTES]` | 把任務放入佇列：代理會撰寫 `AGENTS.md` |

你也可以傳送照片給機器人。看得懂圖片的模型會直接收到圖片。

## 核准危險指令

機器人會顯示一張卡片，上面有指令、原因和按鈕。如果 5 分鐘內沒有人回應，指令就不會執行。[權限與風險](permissions.md)說明每個按鈕的作用。

---

[目錄](README.md) · 下一頁：[Telegram：腳本與重新啟動](telegram-operations.md)
