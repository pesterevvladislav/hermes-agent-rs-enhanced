# 工作階段與歷史記錄

本頁說明如何繼續舊對話、把對話存成檔案、復原變更，以及讓長對話保持快速。

## 繼續對話

Hermes 會在每個步驟之後儲存對話。即使回合失敗或被你停止，已完成的步驟也會保留。

| 指令 | 結果 |
|---|---|
| `hermes-rs -c` | 開啟最新的對話 |
| `hermes-rs --resume ID` | 用 ID 或 ID 的開頭開啟對話 |
| `/resume`、`/sessions` | 顯示已儲存的對話 |
| `/resume ID` | 開啟其中一個對話 |

代理也可以用工具 `session_search` 搜尋舊對話的文字。

## 管理目前的對話

| 指令 | 結果 |
|---|---|
| `/new` | 開始新對話 |
| `/reset` | 清除目前的對話 |
| `/retry` | 重新傳送上一則訊息 |
| `/title [NAME]` | 顯示或變更標題 |
| `/history` | 顯示訊息 |
| `/copy [N]` | 複製一則回答 |
| `/save`、`/load` | 儲存對話，或載入已儲存的對話 |

`/load` 會還原進行中的目標，並讓它處於暫停狀態。

## 復原訊息和檔案變更

| 指令 | 結果 |
|---|---|
| `/undo` | 移除最後一次問答 |
| `/redo` | 把它放回來 |
| `/rewind` | 回到你選擇的訊息 |
| `/rollback [N]` | 還原最近幾個回合變更的檔案 |
| `/diff [staged\|all] [--stat] [PATH]` | 顯示 Git 中的變更 |

`/rollback` 只知道工具 `write_file` 和 `patch` 所做的變更。它無法復原終端機指令所做的事。

## 匯出對話

`/export [PATH]` 會把對話寫成 Markdown：文字、推理過程、工具呼叫和結果。預設的檔案是 `<home>/exports/<session_id>.md`。

分享檔案之前，請先讀過一遍。裡面可能有密碼和私人資料。

## 讓長對話保持快速

`/context` 顯示上下文視窗已使用多少。當請求達到 100,000 個 token 或模型視窗的一半時（以較低者為準），Hermes 會壓縮對話。另一個模型會為舊訊息撰寫摘要。如果失敗，歷史記錄不會改變。

| `config.yaml` 中的設定 | 結果 |
|---|---|
| `session.compression_threshold_tokens: 60000` | 更早壓縮 |
| `session.compression_threshold_tokens: 0` | 只使用視窗一半的限制 |
| `session.compression_enabled: false` | 關閉自動壓縮 |

`/compress` 會立即壓縮對話。

你也可以使用 billion-context 代理伺服器。如果 `config.yaml` 中有位址 `http://127.0.0.1:8787/bili/`，就由代理伺服器負責壓縮。如果 `bili` 沒有在執行，啟動腳本會啟動它。關閉 Hermes 之後，代理伺服器會繼續執行。

## 給代理永久的指示

Hermes 會從 `AGENTS.md`、`AGENTS.override.md`、`CLAUDE.md` 和 `.cursorrules` 讀取專案規則。`/init` 會建立或更新 `AGENTS.md`。

`/memory` 顯示代理在不同對話之間記住的內容。`hermes-rs memory setup` 會連接外部記憶服務。

## 檔案的位置

| 檔案 | 內容 |
|---|---|
| `<home>/sessions/<session_id>.json` | 對話 |
| `<home>/exports/` | 匯出的對話 |
| `<home>/images/` | 附加的圖片 |
| `<home>/logs/hermes.log` | 記錄檔 |

**記錄檔會原封不動地保存所有內容**：訊息、回答、指令和指令的輸出。指令中的密碼在裡面看得到。只有檔案的擁有者可以讀取它。絕對不要把整份記錄檔附加到公開的 issue。

`logging.max_size_mb` 設定記錄檔的大小（預設為 5），`logging.backup_count` 設定舊副本的數量（預設為 3）。

---

[目錄](README.md) · 下一頁：[計畫與目標](plans-and-goals.md)
