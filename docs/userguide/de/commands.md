# Befehle

Diese Seite listet die Befehle des Programms und die Befehle des Chats auf. `hermes-rs --help` und `/help` zeigen dieselben Informationen für Ihre Version.

## Befehle des Programms

Schreiben Sie sie hinter `hermes-rs`.

### Chat und Aufgaben

| Befehl | Zweck |
|---|---|
| kein Befehl | Öffnet den Chat |
| `chat -q "TEXT"` | Führt eine Anfrage aus und beendet sich |
| `send` | Sendet eine Nachricht an Telegram |
| `cron` | Führt Aufgaben nach Zeitplan aus: `list`, `create`, `delete`, `pause`, `resume`, `run`, `history` |
| `sessions` | Listet gespeicherte Chats auf, exportiert sie, benennt sie um und löscht sie |

### Einrichtung

| Befehl | Zweck |
|---|---|
| `setup` | Startet den Einrichtungsassistenten |
| `auth` | Meldet an und ab: `login`, `login-key`, `import`, `logout`, `status` |
| `model` | Zeigt die Modelle mit Zugang und Preis |
| `config` | Zeigt, prüft und ändert Einstellungen |
| `profile` | Listet Profile auf, legt sie an und wechselt sie |
| `memory` | Verbindet einen Speicherdienst: `setup`, `status`, `off` |

### Tools und Erweiterungen

| Befehl | Zweck |
|---|---|
| `tools` | Schaltet Tools ein und aus |
| `skills` | Findet, installiert und prüft Skills |
| `plugins` | Installiert und aktualisiert Plugins |
| `mcp` | Verwaltet MCP-Server |

### Server

| Befehl | Zweck |
|---|---|
| `gateway` | Startet und stoppt den Bot der Messenger und startet ihn neu |
| `serve` | Startet die HTTP-API mit dem Gateway und dem Zeitplan |
| `acp` | Verbindet einen Editor |
| `cloud` | Führt Agenten in der Cloud aus |

### Wartung

| Befehl | Zweck |
|---|---|
| `doctor` | Findet Probleme in der Einrichtung |
| `status` | Zeigt den Zustand |
| `logs` | Zeigt das Log, `-f` zeigt es fortlaufend |
| `backup`, `import` | Sichert die Einstellungen und stellt sie wieder her |
| `update`, `version`, `uninstall` | Aktualisiert das Programm, zeigt die Version, entfernt das Programm |
| `completion` | Gibt das Skript zur Autovervollständigung für Ihre Shell aus |

### Allgemeine Optionen

| Option | Zweck |
|---|---|
| `-c`, `--continue` | Öffnet den neuesten Chat |
| `--resume ID` | Öffnet einen Chat anhand seiner ID |
| `-m MODEL` | Wählt das Modell |
| `-p NAME` | Wählt das Profil |
| `-v` | Zeigt mehr Details |
| `--fullscreen` | Verwendet den Vollbildmodus |

## Befehle des Chats

Geben Sie `/` ein, um die Liste zu sehen. Enter führt den markierten Befehl aus.

### Chat und Verlauf

| Befehl | Zweck |
|---|---|
| `/new`, `/clear` | Startet einen neuen Chat. In Telegram leert `/clear` den aktuellen Chat, genau wie `/reset` |
| `/reset` | Leert den aktuellen Chat |
| `/retry` | Sendet die letzte Nachricht erneut |
| `/undo`, `/redo`, `/rewind` | Geht in den Nachrichten zurück und vor |
| `/resume [ID]`, `/sessions` | Öffnet einen gespeicherten Chat |
| `/save`, `/load`, `/export [PATH]` | Speichert, lädt und exportiert den Chat |
| `/title`, `/history`, `/copy [N]` | Titel, Nachrichten, Kopie einer Antwort |

### Die Arbeit steuern

| Befehl | Zweck |
|---|---|
| `/stop [ID]` | Stoppt die Arbeit oder einen Subagenten |
| `/steer [ID] TEXT` | Korrigiert den Agenten oder einen Subagenten während der Arbeit |
| `/queue TEXT` | Sendet den Text nach der aktuellen Runde |
| `/background TEXT` | Startet eine Hintergrundaufgabe |
| `/agents` | Zeigt die Subagenten |
| `/restart` | Startet das Programm mit demselben Chat neu |

### Pläne, Ziele und Ehre

| Befehl | Zweck |
|---|---|
| `/plan`, `/sync`, `/review`, `/progress` | Arbeitet mit einem [Plan](plans-and-goals.md) |
| `/goal` | Arbeitet mit einem [Ziel](plans-and-goals.md#ein-ziel-setzen) |
| `/honor`, `/score`, `/study` | Zeigt und ändert den [Punktestand und die Lektionen](honor.md). `/score` ist dasselbe wie `/honor` |

### Dateien und Bilder

| Befehl | Zweck |
|---|---|
| `/cd [PATH]` | Zeigt oder wechselt den Arbeitsordner |
| `/diff` | Zeigt die Änderungen in Git |
| `/rollback [N]` | Stellt die Dateien der letzten Runden wieder her |
| `/paste`, `/image PATH` | Hängt ein Bild an |
| `/init [NOTES]` | Schreibt `AGENTS.md` |

### Modell und Kontext

| Befehl | Zweck |
|---|---|
| `/model [NAME]` | Zeigt oder wechselt das Modell |
| `/reasoning` | Blendet die Überlegungen aus oder ein |
| `/usage` | Zeigt die Tokens, die Kosten und das Kontingent |
| `/context`, `/compress` | Zeigt den Kontext oder komprimiert ihn |
| `/memory` | Zeigt das Gedächtnis des Agenten |
| `/personality` | Zeigt oder ändert die Persönlichkeit |

### Einstellungen und Tools

| Befehl | Zweck |
|---|---|
| `/config` | Zeigt oder ändert Einstellungen |
| `/tools`, `/skills`, `/plugins`, `/mcp` | Zeigt, was verbunden ist |
| `/reload_mcp` | Liest die MCP-Server erneut aus den Einstellungen |
| `/verbose` | Blendet die Tool-Zeilen aus oder ein |
| `/yolo` | Schaltet die Rückfragen zu gefährlichen Befehlen aus oder ein |
| `/policy` | Verwaltet Richtlinien. Der Befehl braucht `HERMES_POLICY_ADMIN_TOKEN`. |
| `/status`, `/help`, `/quit` | Zustand, Hilfe, Beenden |

---

[Inhalt](README.md) · Weiter: [Integrationen](integrations.md)
