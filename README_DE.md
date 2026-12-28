# ⚡ Hermes Agent

KI-Agent in Rust. Er ändert Dateien, führt Befehle aus, sucht im Web und bedient einen Browser. Aufgaben erhält er im Terminal, per Telegram oder HTTP.

Nötig ist ein Claude- oder Codex-Abo, ein API-Schlüssel oder Ollama. Ein Befehl installiert den Agenten.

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

Danach ein neues Terminal öffnen, ein Modell verbinden und den Agenten starten:

```bash
hermes-rs setup
hermes-rs
```

**[Handbuch](docs/userguide/de/README.md)** · [Berechtigungen und Risiken](docs/userguide/de/permissions.md)

Basiert auf [Nous Research](https://github.com/NousResearch/hermes-agent) und [Lumio Research](https://github.com/Lumio-Research/hermes-agent-rs). Lizenz: [Unlicense](LICENSE).

[English](README.md) · [Русский](README_ru.md) · [日本語](README_JA.md) · [简体中文](README_ZH.md) · [繁體中文](README_ZH_TW.md) · [Français](README_FR.md) · [Deutsch](README_DE.md) · [Srpski](README_RS.md) · [Italiano](README_IT.md) · [Español](README_ES.md) · [Türkçe](README_TR.md) · [Português](README_PT_BR.md) · [العربية](README_AR.md) · [한국어](README_KO.md)
