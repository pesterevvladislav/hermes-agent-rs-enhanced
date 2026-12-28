# ⚡ Hermes Agent

用 Rust 寫成的 AI 代理。它能修改檔案、執行指令、搜尋網路，也能操作瀏覽器。你可以在終端機或 Telegram 中把任務交給它，也可以透過 HTTP。

你需要以下任一項：Claude 或 Codex 訂閱方案、API 金鑰或 Ollama。一行指令即可安裝代理。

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

**[使用指南](docs/userguide/zh-TW/README.md)** · [權限與風險](docs/userguide/zh-TW/permissions.md)

本專案以 [Nous Research](https://github.com/NousResearch/hermes-agent) 和 [Lumio Research](https://github.com/Lumio-Research/hermes-agent-rs) 的成果為基礎。授權條款：[Unlicense](LICENSE)。

[English](README.md) · [Русский](README_ru.md) · [日本語](README_JA.md) · [简体中文](README_ZH.md) · [繁體中文](README_ZH_TW.md) · [Français](README_FR.md) · [Deutsch](README_DE.md) · [Srpski](README_RS.md) · [Italiano](README_IT.md) · [Español](README_ES.md) · [Türkçe](README_TR.md) · [Português](README_PT_BR.md) · [العربية](README_AR.md) · [한국어](README_KO.md)
