# ⚡ Hermes Agent

Agent IA écrit en Rust. Il modifie des fichiers, exécute des commandes, cherche sur le web et utilise un navigateur. Confiez-lui une tâche dans le terminal, dans Telegram ou par HTTP.

Il faut un abonnement Claude ou Codex, une clé d’API ou Ollama. Installez l’agent avec une seule commande.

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

Ouvrez un nouveau terminal. Connectez ensuite un modèle et lancez l’agent :

```bash
hermes-rs setup
hermes-rs
```

**[Guide](docs/userguide/fr/README.md)** · [Autorisations](docs/userguide/fr/permissions.md)

Basé sur [Nous Research](https://github.com/NousResearch/hermes-agent) et [Lumio Research](https://github.com/Lumio-Research/hermes-agent-rs). Licence : [Unlicense](LICENSE).

[English](README.md) · [Русский](README_ru.md) · [日本語](README_JA.md) · [简体中文](README_ZH.md) · [繁體中文](README_ZH_TW.md) · [Français](README_FR.md) · [Deutsch](README_DE.md) · [Srpski](README_RS.md) · [Italiano](README_IT.md) · [Español](README_ES.md) · [Türkçe](README_TR.md) · [Português](README_PT_BR.md) · [العربية](README_AR.md) · [한국어](README_KO.md)
