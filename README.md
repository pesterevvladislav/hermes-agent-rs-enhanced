# ⚡ Hermes Agent

An AI agent written in Rust. It edits files, runs commands, searches the web and uses a browser. Give it a task in the terminal, in Telegram or over HTTP.

You need a Claude or Codex subscription, an API key or Ollama. Install the agent with one command.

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

Open a new terminal. Then connect a model and start the agent:

```bash
hermes-rs setup
hermes-rs
```

**[User guide](docs/userguide/en/README.md)** · [Permissions and risks](docs/userguide/en/permissions.md)

Based on [Nous Research](https://github.com/NousResearch/hermes-agent) and [Lumio Research](https://github.com/Lumio-Research/hermes-agent-rs). License: [Unlicense](LICENSE).

[English](README.md) · [Русский](README_ru.md) · [日本語](README_JA.md) · [简体中文](README_ZH.md) · [繁體中文](README_ZH_TW.md) · [Français](README_FR.md) · [Deutsch](README_DE.md) · [Srpski](README_RS.md) · [Italiano](README_IT.md) · [Español](README_ES.md) · [Türkçe](README_TR.md) · [Português](README_PT_BR.md) · [العربية](README_AR.md) · [한국어](README_KO.md)
