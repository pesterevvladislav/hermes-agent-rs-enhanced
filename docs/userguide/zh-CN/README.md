# Hermes Agent 用户指南

Hermes 是一个用 Rust 编写的 AI 代理。它能读取和修改文件、运行命令、搜索网页，还能操作浏览器。你可以在终端、Telegram 或通过 HTTP API 给它布置任务。

第一次使用？先读[安装](installation.md)，再读[模型与登录](models.md)。读完这两页，你就可以开始第一次对话了。

## 目录

### 入门

| 页面 | 内容 |
|---|---|
| [安装](installation.md) | 构建程序，与 Python 版 Hermes 并存，使用配置档 |
| [模型与登录](models.md) | 用订阅或密钥登录，切换模型，使用 Ollama |

### 日常使用

| 页面 | 内容 |
|---|---|
| [终端](terminal.md) | 输入消息，用 `@` 查找文件，附加图片，使用消息队列 |
| [会话与历史](sessions.md) | 继续对话，导出对话，撤销更改，压缩上下文 |
| [计划与目标](plans-and-goals.md) | 开工前先批准计划，让代理一直工作到目标完成 |
| [子代理](subagents.md) | 把任务的一部分交给其他代理，并实时查看它们的进展 |

### Telegram

| 页面 | 内容 |
|---|---|
| [Telegram 机器人](telegram.md) | 创建机器人，设定谁可以使用它，在话题中工作 |
| [Telegram：脚本与重启](telegram-operations.md) | 从脚本发送消息，把话题与终端关联，重启机器人 |

### 安全与控制

| 页面 | 内容 |
|---|---|
| [权限与风险](permissions.md) | 哪些命令需要你批准，“Always Allow”会放行什么 |
| [信誉与教训](honor.md) | 给代理打分，让它从错误中学习 |

### 参考

| 页面 | 内容 |
|---|---|
| [命令](commands.md) | 程序和对话中的全部命令 |
| [集成](integrations.md) | HTTP API、MCP、编辑器、钩子、Docker 和 SSH 终端 |
| [开发](development.md) | 源代码结构、客户端应用、测试 |

## 本指南的用语

| 用语 | 含义 |
|---|---|
| `hermes-rs` | 启动程序的命令。创建方法见[安装页面](installation.md)。 |
| `<home>` | 存放你的设置的目录，默认是 `~/.hermes-rs` |
| 轮次 | 你的一条消息，以及代理在给出回答之前所做的全部工作 |
| 会话 | 一次对话及其历史 |
| 网关 | 把代理连接到 Telegram 和其他即时通讯软件的进程 |

## 其他语言

[English](../en/README.md) · [Русский](../ru/README.md) · [日本語](../ja/README.md) · [简体中文](../zh-CN/README.md) · [繁體中文](../zh-TW/README.md) · [Français](../fr/README.md) · [Deutsch](../de/README.md) · [Srpski](../rs/README.md) · [Italiano](../it/README.md) · [Español](../es/README.md) · [Türkçe](../tr/README.md) · [Português](../pt-BR/README.md) · [العربية](../ar/README.md) · [한국어](../ko/README.md)
