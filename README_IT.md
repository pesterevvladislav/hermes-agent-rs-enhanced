# ⚡ Hermes Agent

Agente IA scritto in Rust. Modifica file, esegue comandi, cerca sul web e usa un browser. Puoi affidargli un compito dal terminale, da Telegram o via HTTP.

Ti serve un abbonamento Claude o Codex, una chiave API oppure Ollama. Installa l'agente con un solo comando.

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

Apri un nuovo terminale. Poi collega un modello e avvia l'agente:

```bash
hermes-rs setup
hermes-rs
```

**[Guida utente](docs/userguide/it/README.md)** · [Permessi e rischi](docs/userguide/it/permissions.md)

Basato su [Nous Research](https://github.com/NousResearch/hermes-agent) e [Lumio Research](https://github.com/Lumio-Research/hermes-agent-rs). Licenza: [Unlicense](LICENSE).

[English](README.md) · [Русский](README_ru.md) · [日本語](README_JA.md) · [简体中文](README_ZH.md) · [繁體中文](README_ZH_TW.md) · [Français](README_FR.md) · [Deutsch](README_DE.md) · [Srpski](README_RS.md) · [Italiano](README_IT.md) · [Español](README_ES.md) · [Türkçe](README_TR.md) · [Português](README_PT_BR.md) · [العربية](README_AR.md) · [한국어](README_KO.md)
