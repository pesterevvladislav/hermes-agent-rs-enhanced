# 指令

本頁列出程式的指令和對話的指令。`hermes-rs --help` 和 `/help` 會顯示你所用版本的相同資訊。

## 程式的指令

請把這些指令寫在 `hermes-rs` 後面。

### 對話與任務

| 指令 | 用途 |
|---|---|
| 不加指令 | 開啟對話 |
| `chat -q "TEXT"` | 執行一個請求後結束 |
| `send` | 傳送訊息到 Telegram |
| `cron` | 依排程執行任務：`list`、`create`、`delete`、`pause`、`resume`、`run`、`history` |
| `sessions` | 列出、匯出、重新命名和刪除已儲存的對話 |

### 設定

| 指令 | 用途 |
|---|---|
| `setup` | 啟動設定精靈 |
| `auth` | 登入和登出：`login`、`login-key`、`import`、`logout`、`status` |
| `model` | 顯示模型，以及存取方式和價格 |
| `config` | 顯示、檢查和變更設定 |
| `profile` | 列出、建立和切換設定檔 |
| `memory` | 連接記憶服務：`setup`、`status`、`off` |

### 工具與擴充功能

| 指令 | 用途 |
|---|---|
| `tools` | 開啟和關閉工具 |
| `skills` | 尋找、安裝和檢查技能 |
| `plugins` | 安裝和更新外掛程式 |
| `mcp` | 管理 MCP 伺服器 |

### 伺服器

| 指令 | 用途 |
|---|---|
| `gateway` | 啟動、停止和重新啟動通訊軟體的機器人 |
| `serve` | 啟動 HTTP API，連同閘道和排程 |
| `acp` | 連接編輯器 |
| `cloud` | 在雲端執行代理 |

### 維護

| 指令 | 用途 |
|---|---|
| `doctor` | 找出設定中的問題 |
| `status` | 顯示狀態 |
| `logs` | 顯示記錄檔，`-f` 會持續追蹤 |
| `backup`、`import` | 備份設定和還原設定 |
| `update`、`version`、`uninstall` | 更新程式、顯示版本、移除程式 |
| `completion` | 印出 shell 的自動完成腳本 |

### 常用選項

| 選項 | 用途 |
|---|---|
| `-c`、`--continue` | 開啟最新的對話 |
| `--resume ID` | 用 ID 開啟對話 |
| `-m MODEL` | 選擇模型 |
| `-p NAME` | 選擇設定檔 |
| `-v` | 顯示更多詳細資訊 |
| `--fullscreen` | 使用全螢幕模式 |

## 對話的指令

輸入 `/` 就會看到清單。按 Enter 會執行標示的指令。

### 對話與歷史記錄

| 指令 | 用途 |
|---|---|
| `/new`、`/clear` | 開始新對話。在 Telegram 中，`/clear` 會清除目前的對話，與 `/reset` 相同 |
| `/reset` | 清除目前的對話 |
| `/retry` | 重新傳送上一則訊息 |
| `/undo`、`/redo`、`/rewind` | 在訊息中後退和前進 |
| `/resume [ID]`、`/sessions` | 開啟已儲存的對話 |
| `/save`、`/load`、`/export [PATH]` | 儲存、載入和匯出對話 |
| `/title`、`/history`、`/copy [N]` | 標題、訊息、複製回答 |

### 控制工作

| 指令 | 用途 |
|---|---|
| `/stop [ID]` | 停止工作或一個子代理 |
| `/steer [ID] TEXT` | 在工作進行中糾正代理或一個子代理 |
| `/queue TEXT` | 在目前的回合之後送出文字 |
| `/background TEXT` | 啟動背景任務 |
| `/agents` | 顯示子代理 |
| `/restart` | 重新啟動程式，並回到同一個對話 |

### 計畫、目標與榮譽值

| 指令 | 用途 |
|---|---|
| `/plan`、`/sync`、`/review`、`/progress` | 處理[計畫](plans-and-goals.md) |
| `/goal` | 處理[目標](plans-and-goals.md#設定目標) |
| `/honor`、`/score`、`/study` | 顯示和變更[分數和教訓](honor.md)。`/score` 與 `/honor` 相同 |

### 檔案與圖片

| 指令 | 用途 |
|---|---|
| `/cd [PATH]` | 顯示或變更工作資料夾 |
| `/diff` | 顯示 Git 中的變更 |
| `/rollback [N]` | 還原最近幾個回合的檔案 |
| `/paste`、`/image PATH` | 附加圖片 |
| `/init [NOTES]` | 撰寫 `AGENTS.md` |

### 模型與上下文

| 指令 | 用途 |
|---|---|
| `/model [NAME]` | 顯示或變更模型 |
| `/reasoning` | 隱藏或顯示推理過程 |
| `/usage` | 顯示 token 數、費用和配額 |
| `/context`、`/compress` | 顯示上下文，或壓縮上下文 |
| `/memory` | 顯示代理的記憶 |
| `/personality` | 顯示或變更個性 |

### 設定與工具

| 指令 | 用途 |
|---|---|
| `/config` | 顯示或變更設定 |
| `/tools`、`/skills`、`/plugins`、`/mcp` | 顯示已連接的項目 |
| `/reload_mcp` | 從設定重新讀取 MCP 伺服器 |
| `/verbose` | 隱藏或顯示工具呼叫 |
| `/yolo` | 關閉或開啟危險指令的詢問 |
| `/policy` | 管理原則。需要 `HERMES_POLICY_ADMIN_TOKEN`。 |
| `/status`、`/help`、`/quit` | 狀態、說明、離開 |

---

[目錄](README.md) · 下一頁：[整合](integrations.md)
