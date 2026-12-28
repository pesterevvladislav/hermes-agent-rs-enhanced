# Hermes Agentユーザーガイド

Hermesは、Rustで書かれたAIエージェントです。ファイルの読み取りと変更、コマンドの実行、Web検索、ブラウザの操作ができます。タスクは、ターミナル、Telegram、HTTP APIのいずれかで渡します。

初めての方は、まず[インストール](installation.md)を、次に[モデルとサインイン](models.md)をお読みください。この2ページを読めば、最初のチャットを始められます。

## 目次

### はじめに

| ページ | 内容 |
|---|---|
| [インストール](installation.md) | プログラムのビルド、Python Hermesとの併用、プロファイルの使用 |
| [モデルとサインイン](models.md) | サブスクリプションまたはキーでのサインイン、モデルの切り替え、Ollamaの使用 |

### 日常の作業

| ページ | 内容 |
|---|---|
| [ターミナル](terminal.md) | 入力、`@`によるファイル検索、画像の添付、メッセージキューの使用 |
| [セッションと履歴](sessions.md) | チャットの再開とエクスポート、変更の取り消し、コンテキストの圧縮 |
| [計画と目標](plans-and-goals.md) | 作業前の計画の承認、目標を達成するまでの継続作業 |
| [サブエージェント](subagents.md) | タスクの一部をほかのエージェントに任せる方法、リアルタイムでの確認 |

### Telegram

| ページ | 内容 |
|---|---|
| [Telegramボット](telegram.md) | ボットの作成、利用できるユーザーの指定、トピックでの作業 |
| [Telegram：スクリプトと再起動](telegram-operations.md) | スクリプトからのメッセージ送信、トピックとターミナルの連携、ボットの再起動 |

### 安全と管理

| ページ | 内容 |
|---|---|
| [権限とリスク](permissions.md) | 承認が必要なコマンド、「Always Allow」で許可される範囲 |
| [名誉（Honor）と教訓](honor.md) | エージェントの採点、失敗から学ばせる方法 |

### リファレンス

| ページ | 内容 |
|---|---|
| [コマンド](commands.md) | プログラムとチャットのすべてのコマンド |
| [外部連携](integrations.md) | HTTP API、MCP、エディター、フック、DockerとSSHのターミナル |
| [開発](development.md) | ソースコードの構成、クライアントアプリ、テスト |

## このガイドで使う用語

| 用語 | 意味 |
|---|---|
| `hermes-rs` | プログラムを起動するコマンド。作成方法は[インストールのページ](installation.md)を参照。 |
| `<home>` | 設定を保存するフォルダー。既定では`~/.hermes-rs`。 |
| ターン | ユーザーのメッセージ1件と、回答までにエージェントが行うすべての作業 |
| セッション | 1つのチャットとその履歴 |
| ゲートウェイ | エージェントをTelegramなどのメッセンジャーに接続するプロセス |

## ほかの言語

[English](../en/README.md) · [Русский](../ru/README.md) · [日本語](../ja/README.md) · [简体中文](../zh-CN/README.md) · [繁體中文](../zh-TW/README.md) · [Français](../fr/README.md) · [Deutsch](../de/README.md) · [Srpski](../rs/README.md) · [Italiano](../it/README.md) · [Español](../es/README.md) · [Türkçe](../tr/README.md) · [Português](../pt-BR/README.md) · [العربية](../ar/README.md) · [한국어](../ko/README.md)
