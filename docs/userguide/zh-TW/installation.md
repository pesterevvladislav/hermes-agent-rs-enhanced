# 安裝

本頁說明如何建置 Hermes、開始第一次對話，並讓設定與 Python 版 Hermes 分開。

## 一行指令安裝

安裝程式不需要系統管理員權限。它會為目前的使用者加入 `hermes-rs` 指令，並把設定存放在 `~/.hermes-rs`。

**Linux**

```bash
curl -fsSL https://raw.githubusercontent.com/pesterevvladislav/hermes-agent-rs-enhanced/refs/heads/main/scripts/install.sh | sh
```

**macOS**

```bash
curl -fsSL https://raw.githubusercontent.com/pesterevvladislav/hermes-agent-rs-enhanced/refs/heads/main/scripts/install.sh | sh
```

**Windows (PowerShell)**

```powershell
irm https://raw.githubusercontent.com/pesterevvladislav/hermes-agent-rs-enhanced/refs/heads/main/scripts/install.ps1 | iex
```

開啟新的終端機。接著連接模型並啟動代理：

```bash
hermes-rs setup
hermes-rs
```

只有從原始碼建置程式時，才需要後面兩節。

## 建置與啟動

你需要 Git、Rust 和 Cargo。請在儲存庫的根目錄執行這些指令：

```bash
cargo build -p hermes-cli
scripts/hermes setup
scripts/hermes
```

`setup` 會詢問模型和金鑰。輸入金鑰時，畫面不會顯示內容。

在對話中選擇模型，然後交付任務：

```text
/model
找出 CLI 的進入點，並說明請求如何傳到模型。
```

如果要從腳本執行單一任務，請使用 `chat -q`：

```bash
scripts/hermes chat -q "Show which files are changed in Git"
```

## 建立 hermes-rs 指令

其他頁面都使用簡短的名稱 `hermes-rs`。請把 `~/.local/bin` 加入 `PATH`，然後建立連結，只需要做一次：

```bash
mkdir -p "$HOME/.local/bin"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs"
hermes-rs
```

這個腳本會從 `target/debug/hermes` 和 `target/release/hermes` 中，啟動較新的那個建置版本。修改原始碼之後，請重新建置。`HERMES_USE_CARGO=1 hermes-rs` 一律透過 Cargo 啟動。

## 與 Python 版 Hermes 並存

這兩個程式不共用設定：

| 程式 | 設定資料夾 |
|---|---|
| Python 版 `hermes` | `~/.hermes` |
| `hermes-rs` | `~/.hermes-rs` |

每個資料夾都有自己的 `config.yaml` 和 `.env`。變數 `HERMES_HOME` 可以指定其他資料夾。在本指南中，`<home>` 是目前使用中的資料夾。

如果你不透過腳本，而是直接啟動執行檔，它會使用 `~/.hermes`。請設定 `HERMES_HOME`，讓兩邊的設定保持分開。

## 使用設定檔

設定檔（profile）是一組獨立的設定，存放在 `<home>/profiles/<name>`。用 `-p` 選擇設定檔：

```bash
hermes-rs -p work
```

啟動腳本還認得兩個連結名稱。它們分別選擇設定檔 `master-codex` 和 `master-opencode`：

```bash
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-codex"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-opencode"
```

如果你從 Python 版 Hermes 複製設定檔，請檢查登入、hook 和核准規則。OpenCode Console 的設定檔可以使用 Responses API 和 `key_cmd`（印出存取權杖的指令）。這時 Console 工作區的規則會套用到每一次工具呼叫，並且可以封鎖該呼叫。

## 建置 release 版本

```bash
cargo build --release -p hermes-cli
```

產生的檔案是 `target/release/hermes`。你可以把它複製到系統和處理器類型相同的另一台電腦。

## 在 Docker 中執行

本儲存庫的 `Dockerfile` 會建置程式，並把所有資料存放在 `/data`。請在該處掛載永久磁碟區。容器以使用者 `hermes` 執行，不使用 root。

## 安裝 Lumio Research 的建置版本

本專案以 Lumio Research 的移植版本為基礎。他們的建置版本比本儲存庫舊，或功能與本儲存庫不同。

安裝程式會偵測你的系統和處理器：

```bash
curl -fsSL https://raw.githubusercontent.com/Lumio-Research/hermes-agent-rs/main/scripts/install.sh | bash
```

Cargo 可以從 Git 建置同一個專案：

```bash
cargo install --git https://github.com/Lumio-Research/hermes-agent-rs hermes-cli --locked
```

另外也有[建置好的檔案](https://github.com/Lumio-Research/hermes-agent-rs/releases)和 Docker 映像檔 `ghcr.io/lumio-research/hermes-agent-rs`。該映像檔把資料存放在 `/root/.hermes`。

---

[目錄](README.md) · 下一頁：[模型與登入](models.md)
