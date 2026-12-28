# Hermes Agent 使用指南

Hermes 是用 Rust 寫成的 AI 代理。它能讀取和修改檔案、執行指令、搜尋網路，也能操作瀏覽器。你可以在終端機或 Telegram 中把任務交給它，也可以透過 HTTP API。

第一次使用？請先讀[安裝](installation.md)，再讀[模型與登入](models.md)。讀完這兩頁，你就能開始第一次對話。

## 目錄

### 開始使用

| 頁面 | 你會學到 |
|---|---|
| [安裝](installation.md) | 建置程式、與 Python 版 Hermes 並存、使用設定檔 |
| [模型與登入](models.md) | 用訂閱方案或金鑰登入、切換模型、使用 Ollama |

### 日常工作

| 頁面 | 你會學到 |
|---|---|
| [終端機](terminal.md) | 輸入訊息、用 `@` 尋找檔案、附加圖片、使用訊息佇列 |
| [工作階段與歷史記錄](sessions.md) | 繼續對話、匯出對話、復原變更、壓縮上下文 |
| [計畫與目標](plans-and-goals.md) | 動工前先核准計畫，讓代理一直工作到目標完成 |
| [子代理](subagents.md) | 把任務的一部分交給其他代理，並即時觀看它們工作 |

### Telegram

| 頁面 | 你會學到 |
|---|---|
| [Telegram 機器人](telegram.md) | 建立機器人、決定誰能使用、在主題中工作 |
| [Telegram：腳本與重新啟動](telegram-operations.md) | 從腳本傳送訊息、把主題連結到終端機、重新啟動機器人 |

### 安全與控制

| 頁面 | 你會學到 |
|---|---|
| [權限與風險](permissions.md) | 哪些指令需要你核准，以及「Always Allow」允許什麼 |
| [榮譽值（Honor）與教訓](honor.md) | 為代理評分，讓它從錯誤中學習 |

### 參考資料

| 頁面 | 你會學到 |
|---|---|
| [指令](commands.md) | 程式和對話的所有指令 |
| [整合](integrations.md) | HTTP API、MCP、編輯器、hook、Docker 與 SSH 終端機 |
| [開發](development.md) | 原始碼結構、用戶端應用程式、測試 |

## 本指南的用語

| 用語 | 意思 |
|---|---|
| `hermes-rs` | 啟動程式的指令。[安裝頁面](installation.md)說明如何建立它。 |
| `<home>` | 存放設定的資料夾，預設是 `~/.hermes-rs` |
| 回合 | 你的一則訊息，加上代理在回答之前所做的全部工作 |
| 工作階段 | 一個對話及其歷史記錄 |
| 閘道 | 把代理連接到 Telegram 和其他通訊軟體的處理程序 |

## 其他語言

[English](../en/README.md) · [Русский](../ru/README.md) · [日本語](../ja/README.md) · [简体中文](../zh-CN/README.md) · [繁體中文](../zh-TW/README.md) · [Français](../fr/README.md) · [Deutsch](../de/README.md) · [Srpski](../rs/README.md) · [Italiano](../it/README.md) · [Español](../es/README.md) · [Türkçe](../tr/README.md) · [Português](../pt-BR/README.md) · [العربية](../ar/README.md) · [한국어](../ko/README.md)
