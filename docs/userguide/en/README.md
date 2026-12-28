# Hermes Agent user guide

Hermes is an AI agent written in Rust. It reads and changes files, runs commands, searches the web and works with a browser. You give it a task in the terminal, in Telegram or through an HTTP API.

New here? Read [Installation](installation.md), then [Models and sign-in](models.md). After these two pages you can start your first chat.

## Contents

### Start

| Page | What you learn |
|---|---|
| [Installation](installation.md) | Build the program, run it next to Python Hermes, use profiles |
| [Models and sign-in](models.md) | Sign in with a subscription or a key, switch models, use Ollama |

### Daily work

| Page | What you learn |
|---|---|
| [Terminal](terminal.md) | Type, find files with `@`, attach pictures, use the message queue |
| [Sessions and history](sessions.md) | Continue a chat, export it, undo changes, compress the context |
| [Plans and goals](plans-and-goals.md) | Approve a plan before the work, let the agent work until the goal is done |
| [Sub-agents](subagents.md) | Give parts of a task to other agents and watch them live |

### Telegram

| Page | What you learn |
|---|---|
| [Telegram bot](telegram.md) | Create the bot, choose who can use it, work in topics |
| [Telegram: scripts and restarts](telegram-operations.md) | Send messages from a script, link a topic to a terminal, restart the bot |

### Safety and control

| Page | What you learn |
|---|---|
| [Permissions and risks](permissions.md) | Which commands need your approval and what "Always Allow" allows |
| [Honor and lessons](honor.md) | Score the agent and make it learn from mistakes |

### Reference

| Page | What you learn |
|---|---|
| [Commands](commands.md) | All commands of the program and of the chat |
| [Integrations](integrations.md) | HTTP API, MCP, editors, hooks, Docker and SSH terminals |
| [Development](development.md) | Source code structure, client apps, tests |

## Words used in this guide

| Word | Meaning |
|---|---|
| `hermes-rs` | The command that starts the program. The [installation page](installation.md) shows how to create it. |
| `<home>` | The folder with your settings, `~/.hermes-rs` by default |
| Turn | One message from you and all the work of the agent until its answer |
| Session | One chat with its history |
| Gateway | The process that connects the agent to Telegram and other messengers |

## Other languages

[English](../en/README.md) · [Русский](../ru/README.md) · [日本語](../ja/README.md) · [简体中文](../zh-CN/README.md) · [繁體中文](../zh-TW/README.md) · [Français](../fr/README.md) · [Deutsch](../de/README.md) · [Srpski](../rs/README.md) · [Italiano](../it/README.md) · [Español](../es/README.md) · [Türkçe](../tr/README.md) · [Português](../pt-BR/README.md) · [العربية](../ar/README.md) · [한국어](../ko/README.md)
