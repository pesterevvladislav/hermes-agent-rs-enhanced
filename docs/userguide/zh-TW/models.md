# 模型與登入

本頁說明如何連接模型：使用訂閱方案、使用 API 金鑰，或在你自己的電腦上執行。

## 用訂閱方案登入

```bash
hermes-rs auth login anthropic
hermes-rs auth login openai-codex
hermes-rs auth status
```

Anthropic 會在瀏覽器中開啟登入頁面。Codex 會顯示一組代碼，你要在它的網站上輸入。Hermes 會保存自己的登入資料，並更新權杖。

`auth status` 顯示登入的來源和到期時間。`auth logout` 會登出。

## 使用 API 金鑰

把金鑰寫入 `<home>/.env`：

```bash
ANTHROPIC_API_KEY=your-key
```

`hermes-rs auth import openrouter` 會匯入 OpenRouter 金鑰。

如果同一項設定出現在多個地方，優先順序如下：

1. 處理程序的環境變數；
2. `.env` 檔案；
3. `config.yaml`。

當一個值取代另一個值時，記錄檔會寫明。

## 選擇模型

| 指令 | 結果 |
|---|---|
| `/model` | 顯示你可以使用的模型 |
| `/model gpt-4o` | 檢查該模型並切換過去 |
| `hermes-rs model` | 在對話之外顯示同一份清單 |
| `hermes-rs -m MODEL` | 用這個模型開始對話 |

清單即時取自 Anthropic、Codex 和 OpenAI。標籤表示你的付費方式：`[Claude plan]` 或 `[Codex plan]` 代表訂閱方案，`[Paid $in/$out]` 代表金鑰。價格以美元計，單位是每 100 萬個 token。

## 查看用量與配額

`/usage` 顯示 token 數、工作階段的費用，以及上一次請求中來自快取的比例。使用 Anthropic、Codex 和 OpenRouter 時，還會顯示帳號的用量。

使用 Claude 或 Codex 訂閱方案時，狀態列會顯示剩餘的配額：

```text
5 小時 ▰▰▰▰▰▰▰▱▱▱ 剩餘 70%，2h 35m 後重設 │ 每週 ▰▰▱▱▱▱▱▱▱▱ 剩餘 25%，8h 35m 後重設
```

低於 50%、25% 和 5% 時，顏色會改變。符號 `~` 表示數字是舊的。破折號表示供應商沒有傳送資料。視窗較窄時，只會保留百分比。

Hermes 可以在配額用完之前停止工作。請參閱[計畫與目標](plans-and-goals.md#在配額用完前停止)。

## 透過 Ollama 使用本機模型

啟動 [Ollama](https://ollama.com)，然後選擇你已安裝的模型：`/model ollama:qwen:latest`。不需要金鑰。

如果要保留這個選擇，請寫入 `config.yaml`：

```yaml
model: ollama:qwen:latest
llm_providers:
  ollama:
    num_ctx: 32768
```

| 設定 | Hermes 依序查找的位置 |
|---|---|
| 位址 | `llm_providers.ollama.base_url`，然後 `OLLAMA_HOST`，然後 `http://127.0.0.1:11434` |
| 上下文大小 | `llm_providers.ollama.num_ctx`，然後模型的 `num_ctx`，然後模型的視窗大小，最多 65,536 個 token |

上下文越大，需要的記憶體越多。

## 請求失敗時

遇到串流中斷、伺服器暫時錯誤或速率限制時，Hermes 會重新傳送請求。如果模型只傳回推理過程，Hermes 會要求它完成回答。記錄檔 `<home>/logs/hermes.log` 會顯示每個錯誤的模型和請求 ID。

---

[目錄](README.md) · 下一頁：[終端機](terminal.md)
