# ⚡ Hermes Agent

用 Rust 编写的 AI 代理。它能修改文件、运行命令、搜索网页，还能操作浏览器。你可以在终端、Telegram 或通过 HTTP 给它布置任务。

你需要以下三者之一：Claude 或 Codex 订阅、API 密钥、Ollama。一条命令即可安装代理。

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

打开一个新终端。然后连接模型并启动代理：

```bash
hermes-rs setup
hermes-rs
```

**[用户指南](docs/userguide/zh-CN/README.md)** · [权限与风险](docs/userguide/zh-CN/permissions.md)

本项目基于 [Nous Research](https://github.com/NousResearch/hermes-agent) 和 [Lumio Research](https://github.com/Lumio-Research/hermes-agent-rs) 的成果。许可证：[Unlicense](LICENSE)。

[English](README.md) · [Русский](README_ru.md) · [日本語](README_JA.md) · [简体中文](README_ZH.md) · [繁體中文](README_ZH_TW.md) · [Français](README_FR.md) · [Deutsch](README_DE.md) · [Srpski](README_RS.md) · [Italiano](README_IT.md) · [Español](README_ES.md) · [Türkçe](README_TR.md) · [Português](README_PT_BR.md) · [العربية](README_AR.md) · [한국어](README_KO.md)
