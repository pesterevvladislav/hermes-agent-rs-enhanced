# ⚡ Hermes Agent

Agente de IA escrito em Rust. Ele altera arquivos, executa comandos, pesquisa na web e usa o navegador. Passe uma tarefa pelo terminal, pelo Telegram ou por HTTP.

Requer uma assinatura do Claude ou do Codex, uma chave de API ou o Ollama. Instale o agente com um único comando.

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

Abra um novo terminal. Depois, conecte um modelo e inicie o agente:

```bash
hermes-rs setup
hermes-rs
```

**[Guia](docs/userguide/pt-BR/README.md)** · [Permissões e riscos](docs/userguide/pt-BR/permissions.md)

Baseado em [Nous Research](https://github.com/NousResearch/hermes-agent) e [Lumio Research](https://github.com/Lumio-Research/hermes-agent-rs). Licença: [Unlicense](LICENSE).

[English](README.md) · [Русский](README_ru.md) · [日本語](README_JA.md) · [简体中文](README_ZH.md) · [繁體中文](README_ZH_TW.md) · [Français](README_FR.md) · [Deutsch](README_DE.md) · [Srpski](README_RS.md) · [Italiano](README_IT.md) · [Español](README_ES.md) · [Türkçe](README_TR.md) · [Português](README_PT_BR.md) · [العربية](README_AR.md) · [한국어](README_KO.md)
