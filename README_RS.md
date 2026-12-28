# ⚡ Hermes Agent

AI agent napisan u Rustu. Menja fajlove, pokreće komande, pretražuje veb i koristi pregledač. Zadatke mu dajete u terminalu, u Telegramu ili preko HTTP-a.

Potrebna je pretplata na Claude ili Codex, API ključ ili Ollama. Instalirajte agenta jednom komandom.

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

Otvorite novi terminal. Zatim povežite model i pokrenite agenta:

```bash
hermes-rs setup
hermes-rs
```

**[Uputstvo](docs/userguide/rs/README.md)** · [Dozvole i rizici](docs/userguide/rs/permissions.md)

Osnova: [Nous Research](https://github.com/NousResearch/hermes-agent) i [Lumio Research](https://github.com/Lumio-Research/hermes-agent-rs). Licenca: [Unlicense](LICENSE).

[English](README.md) · [Русский](README_ru.md) · [日本語](README_JA.md) · [简体中文](README_ZH.md) · [繁體中文](README_ZH_TW.md) · [Français](README_FR.md) · [Deutsch](README_DE.md) · [Srpski](README_RS.md) · [Italiano](README_IT.md) · [Español](README_ES.md) · [Türkçe](README_TR.md) · [Português](README_PT_BR.md) · [العربية](README_AR.md) · [한국어](README_KO.md)
