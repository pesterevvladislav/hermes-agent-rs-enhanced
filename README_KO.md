# ⚡ Hermes Agent

Rust로 만든 AI 에이전트입니다. 파일을 수정하고, 명령을 실행하고, 웹을 검색하고, 브라우저를 다룹니다. 작업은 터미널, Telegram 또는 HTTP로 맡길 수 있습니다.

Claude 또는 Codex 구독, API 키, Ollama 중 하나가 필요합니다. 명령 하나로 에이전트를 설치하세요.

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

새 터미널을 여세요. 그런 다음 모델을 연결하고 에이전트를 시작하세요.

```bash
hermes-rs setup
hermes-rs
```

**[사용자 가이드](docs/userguide/ko/README.md)** · [권한과 위험](docs/userguide/ko/permissions.md)

[Nous Research](https://github.com/NousResearch/hermes-agent)와 [Lumio Research](https://github.com/Lumio-Research/hermes-agent-rs)의 작업을 바탕으로 합니다. 라이선스: [Unlicense](LICENSE).

[English](README.md) · [Русский](README_ru.md) · [日本語](README_JA.md) · [简体中文](README_ZH.md) · [繁體中文](README_ZH_TW.md) · [Français](README_FR.md) · [Deutsch](README_DE.md) · [Srpski](README_RS.md) · [Italiano](README_IT.md) · [Español](README_ES.md) · [Türkçe](README_TR.md) · [Português](README_PT_BR.md) · [العربية](README_AR.md) · [한국어](README_KO.md)
