# 開發

本頁適合要修改原始碼的人。內容包括專案的結構、用戶端應用程式，以及送出 pull request 之前的檢查。

## 建置與檢查

你需要 Rust 和 Cargo。用戶端應用程式還需要 Node.js 20 或更新的版本、npm 和 pnpm。

```bash
cargo build -p hermes-cli
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

## 原始碼結構

Rust 套件位於 `crates/`。表格省略了前綴 `hermes-`。

| 套件 | 用途 |
|---|---|
| `cli`、`file-search` | 指令、終端機介面、用 `@` 搜尋 |
| `agent`、`intelligence` | 代理迴圈、供應商、模型選擇、上下文、記憶 |
| `core`、`config` | 共用型別、錯誤、trait 和設定 |
| `tools`、`environments`、`skills` | 工具、核准、終端機和技能 |
| `gateway`、`server`、`cron` | 通訊軟體、HTTP、WebSocket 和排程 |
| `mcp`、`acp`、`bus`、`transport` | 協定和訊息傳輸 |
| `eval`、`parity-tests`、`telemetry` | 基準測試、與參考版本的比較、OpenTelemetry 和 Prometheus |

主要的 trait 有 `LlmProvider`、`ToolHandler`、`PlatformAdapter`、`TerminalBackend`、`MemoryProvider` 和 `AgentService`。工具呼叫可以採用 Hermes、Anthropic、OpenAI、Qwen、Llama 或 DeepSeek 的格式。Hermes 也能自行判斷格式。

通訊軟體的轉接器是 `hermes-gateway` 的 Cargo feature。如果要測試其中一個，請開啟它的 feature：

```bash
cargo test -p hermes-gateway --features telegram
```

## 用戶端應用程式

每個區塊都從儲存庫的根目錄開始。應用程式和 SDK 會在連接埠 8787 上尋找伺服器，所以請用 `hermes-rs serve --port 8787` 啟動它。billion-context 代理伺服器也使用這個連接埠：不要讓兩者同時在這個連接埠上執行。

網頁面板使用 React 和 Vite。它的開發伺服器會把 `/api` 請求傳送到這個連接埠：

```bash
cd apps/dashboard
npm install
npm run dev
```

網頁應用程式和 Linux、macOS、Windows 的 Electron 應用程式是同一個專案。另請參閱 [Electron 檢查清單](../../../apps/web-app/electron/TAURI_PARITY.md)。

```bash
cd apps/web-app
pnpm install
pnpm dev:web       # 網頁應用程式
pnpm dev:desktop   # Electron 應用程式
pnpm dist:linux    # Linux 安裝套件，另有 dist:mac 和 dist:win
```

行動應用程式使用 React Native 和 Expo。它會即時顯示工作階段和回答：

```bash
cd apps/mobile-app
pnpm install
pnpm ios       # iOS 模擬器
pnpm android   # Android 模擬器
pnpm start     # Expo Go
```

## 協定 SDK

TypeScript SDK 用來連接編輯器或其他用戶端。最後兩個指令需要執行中的伺服器：

```bash
cd sdk/typescript
pnpm install
pnpm build
pnpm test
HERMES_E2E_BASE=http://127.0.0.1:8787 pnpm test:e2e
HERMES_SCHEMA_BASE=http://127.0.0.1:8787 pnpm sync:protocol
```

## 送出 pull request 之前

1. 閱讀[行為準則](../../../CODE_OF_CONDUCT.md)。它說明如何撰寫 commit，以及如何避免把金鑰和個人資料放進 commit。
2. 執行本頁開頭的四個指令。
3. 針對你變更的部分執行腳本：

| `scripts/ci/` 中的腳本 | 檢查的內容 |
|---|---|
| `smoke.sh` | release 建置 |
| `keypath-e2e.sh` | 主要情境 |
| `protocol-sdk-check.sh` | 協定 SDK |
| `protocol-e2e-local.sh` | SDK 與本機伺服器。它會自行啟動和停止伺服器。 |
| `protocol-matrix-check.sh` | Rust、TypeScript 和行動應用程式的協定是否相同 |
| `electron-check.sh` | Electron 應用程式 |
| `mobile-check.sh` | 行動應用程式 |

變更網頁面板之後，請在 `apps/dashboard` 中執行 `npm run build`。[CI/CD 說明](../../../CI_CD_RUNBOOK.md)介紹用戶端的發行方式。

## 來源與授權

本專案以 [Nous Research](https://nousresearch.com) 的 [Hermes Agent](https://github.com/NousResearch/hermes-agent) 和 Lumio Research 的 [Rust 移植版本](https://github.com/Lumio-Research/hermes-agent-rs)為基礎。參考版本是 [`v2026.4.13`](https://github.com/NousResearch/hermes-agent/tree/v2026.4.13)，commit 為 `1af2e18d408a9dcc2c61d6fc1eef5c6667f8e254`。

授權條款：[Unlicense](../../../LICENSE)。

---

[目錄](README.md)
