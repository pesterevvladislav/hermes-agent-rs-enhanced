# ⚡ Hermes Agent

Rust ile yazılmış yapay zekâ ajanı. Dosya düzenler, komut çalıştırır, web'de arama yapar, tarayıcı kullanır. Görevi terminalden, Telegram'dan veya HTTP ile verin.

Claude veya Codex aboneliği, API anahtarı ya da Ollama gerekir. Ajanı tek komutla kurun.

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

Yeni bir terminal açın. Ardından bir model bağlayın ve ajanı başlatın:

```bash
hermes-rs setup
hermes-rs
```

**[Kılavuz](docs/userguide/tr/README.md)** · [İzinler ve riskler](docs/userguide/tr/permissions.md)

[Nous Research](https://github.com/NousResearch/hermes-agent) ve [Lumio Research](https://github.com/Lumio-Research/hermes-agent-rs) temel alınmıştır. Lisans: [Unlicense](LICENSE).

[English](README.md) · [Русский](README_ru.md) · [日本語](README_JA.md) · [简体中文](README_ZH.md) · [繁體中文](README_ZH_TW.md) · [Français](README_FR.md) · [Deutsch](README_DE.md) · [Srpski](README_RS.md) · [Italiano](README_IT.md) · [Español](README_ES.md) · [Türkçe](README_TR.md) · [Português](README_PT_BR.md) · [العربية](README_AR.md) · [한국어](README_KO.md)
