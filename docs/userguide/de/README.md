# Benutzerhandbuch für Hermes Agent

Hermes ist ein KI-Agent, der in Rust geschrieben ist. Er liest und ändert Dateien, führt Befehle aus, sucht im Web und bedient einen Browser. Sie geben ihm Aufgaben im Terminal, in Telegram oder über eine HTTP-API.

Neu hier? Beginnen Sie mit [Installation](installation.md) und lesen Sie danach [Modelle und Anmeldung](models.md). Nach diesen beiden Seiten können Sie Ihren ersten Chat starten.

## Inhalt

### Einstieg

| Seite | Was Sie lernen |
|---|---|
| [Installation](installation.md) | Das Programm bauen, neben Python Hermes betreiben, Profile verwenden |
| [Modelle und Anmeldung](models.md) | Mit einem Abo oder einem Schlüssel anmelden, Modelle wechseln, Ollama verwenden |

### Tägliche Arbeit

| Seite | Was Sie lernen |
|---|---|
| [Terminal](terminal.md) | Nachrichten eingeben, Dateien mit `@` finden, Bilder anhängen, die Warteschlange nutzen |
| [Sitzungen und Verlauf](sessions.md) | Einen Chat fortsetzen und exportieren, Änderungen rückgängig machen, den Kontext komprimieren |
| [Pläne und Ziele](plans-and-goals.md) | Einen Plan vor der Arbeit freigeben, den Agenten arbeiten lassen, bis das Ziel erreicht ist |
| [Subagenten](subagents.md) | Teile einer Aufgabe an andere Agenten geben und ihnen live zusehen |

### Telegram

| Seite | Was Sie lernen |
|---|---|
| [Telegram-Bot](telegram.md) | Den Bot anlegen, festlegen, wer ihn nutzen darf, in Themen arbeiten |
| [Telegram: Skripte und Neustarts](telegram-operations.md) | Nachrichten aus einem Skript senden, ein Thema mit einem Terminal verbinden, den Bot neu starten |

### Sicherheit und Kontrolle

| Seite | Was Sie lernen |
|---|---|
| [Berechtigungen und Risiken](permissions.md) | Welche Befehle Ihre Freigabe brauchen und was „Always Allow“ erlaubt |
| [Ehre und Lektionen](honor.md) | Den Agenten bewerten und ihn aus Fehlern lernen lassen |

### Referenz

| Seite | Was Sie lernen |
|---|---|
| [Befehle](commands.md) | Alle Befehle des Programms und des Chats |
| [Integrationen](integrations.md) | HTTP-API, MCP, Editoren, Hooks, Docker- und SSH-Terminals |
| [Entwicklung](development.md) | Aufbau des Quellcodes, Client-Apps, Tests |

## Begriffe in diesem Handbuch

| Begriff | Bedeutung |
|---|---|
| `hermes-rs` | Der Befehl, der das Programm startet. Die [Installationsseite](installation.md) zeigt, wie Sie ihn anlegen. |
| `<home>` | Der Ordner mit Ihren Einstellungen, standardmäßig `~/.hermes-rs` |
| Runde | Eine Nachricht von Ihnen und die gesamte Arbeit des Agenten bis zu seiner Antwort |
| Sitzung | Ein Chat mit seinem Verlauf |
| Gateway | Der Prozess, der den Agenten mit Telegram und anderen Messengern verbindet |

## Andere Sprachen

[English](../en/README.md) · [Русский](../ru/README.md) · [日本語](../ja/README.md) · [简体中文](../zh-CN/README.md) · [繁體中文](../zh-TW/README.md) · [Français](../fr/README.md) · [Deutsch](../de/README.md) · [Srpski](../rs/README.md) · [Italiano](../it/README.md) · [Español](../es/README.md) · [Türkçe](../tr/README.md) · [Português](../pt-BR/README.md) · [العربية](../ar/README.md) · [한국어](../ko/README.md)
