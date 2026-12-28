# ⚡ Hermes Agent

ИИ-агент на Rust. Он меняет файлы, запускает команды, ищет в интернете и работает с браузером. Задачу можно дать в терминале, в Telegram или по HTTP.

Нужна подписка Claude или Codex, ключ API или Ollama. Установите агента одной командой.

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

Откройте новый терминал. Затем подключите модель и запустите агента:

```bash
hermes-rs setup
hermes-rs
```

**[Руководство](docs/userguide/ru/README.md)** · [Разрешения и риски](docs/userguide/ru/permissions.md)

Основа: [Nous Research](https://github.com/NousResearch/hermes-agent) и [Lumio Research](https://github.com/Lumio-Research/hermes-agent-rs). Лицензия: [Unlicense](LICENSE).

[English](README.md) · [Русский](README_ru.md) · [日本語](README_JA.md) · [简体中文](README_ZH.md) · [繁體中文](README_ZH_TW.md) · [Français](README_FR.md) · [Deutsch](README_DE.md) · [Srpski](README_RS.md) · [Italiano](README_IT.md) · [Español](README_ES.md) · [Türkçe](README_TR.md) · [Português](README_PT_BR.md) · [العربية](README_AR.md) · [한국어](README_KO.md)
