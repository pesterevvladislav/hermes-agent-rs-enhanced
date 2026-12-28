# Sitzungen und Verlauf

Diese Seite zeigt, wie Sie einen alten Chat fortsetzen, ihn als Datei speichern, Änderungen rückgängig machen und einen langen Chat schnell halten.

## Einen Chat fortsetzen

Hermes speichert den Chat nach jedem Schritt. Wenn eine Runde fehlschlägt oder Sie sie stoppen, bleiben die fertigen Schritte erhalten.

| Befehl | Ergebnis |
|---|---|
| `hermes-rs -c` | Öffnet den neuesten Chat |
| `hermes-rs --resume ID` | Öffnet einen Chat anhand seiner ID oder des Anfangs der ID |
| `/resume`, `/sessions` | Zeigt die gespeicherten Chats |
| `/resume ID` | Öffnet einen davon |

Der Agent kann mit dem Tool `session_search` auch den Text alter Chats durchsuchen.

## Den aktuellen Chat verwalten

| Befehl | Ergebnis |
|---|---|
| `/new` | Startet einen neuen Chat |
| `/reset` | Leert den aktuellen Chat |
| `/retry` | Sendet die letzte Nachricht erneut |
| `/title [NAME]` | Zeigt oder ändert den Titel |
| `/history` | Zeigt die Nachrichten |
| `/copy [N]` | Kopiert eine Antwort |
| `/save`, `/load` | Speichert den Chat oder lädt einen gespeicherten |

`/load` stellt ein aktives Ziel im pausierten Zustand wieder her.

## Nachrichten und Dateiänderungen rückgängig machen

| Befehl | Ergebnis |
|---|---|
| `/undo` | Entfernt die letzte Nachricht samt Antwort |
| `/redo` | Stellt beides wieder her |
| `/rewind` | Geht zu einer Nachricht zurück, die Sie auswählen |
| `/rollback [N]` | Stellt die Dateien wieder her, die in den letzten Runden geändert wurden |
| `/diff [staged\|all] [--stat] [PATH]` | Zeigt die Änderungen in Git |

`/rollback` kennt nur die Änderungen der Tools `write_file` und `patch`. Was ein Terminalbefehl getan hat, kann es nicht rückgängig machen.

## Einen Chat exportieren

`/export [PATH]` schreibt den Chat als Markdown: Text, Überlegungen, Tool-Aufrufe und Ergebnisse. Die Standarddatei ist `<home>/exports/<session_id>.md`.

Lesen Sie die Datei, bevor Sie sie weitergeben. Sie kann Passwörter und private Daten enthalten.

## Einen langen Chat schnell halten

`/context` zeigt, wie voll das Kontextfenster ist. Hermes komprimiert den Chat, wenn eine Anfrage 100.000 Tokens oder die Hälfte des Modellfensters erreicht. Es gilt der niedrigere Wert. Ein zweites Modell schreibt eine Zusammenfassung der alten Nachrichten. Schlägt das fehl, ändert sich der Verlauf nicht.

| Einstellung in `config.yaml` | Ergebnis |
|---|---|
| `session.compression_threshold_tokens: 60000` | Komprimiert früher |
| `session.compression_threshold_tokens: 0` | Verwendet nur die Grenze beim halben Fenster |
| `session.compression_enabled: false` | Schaltet das automatische Komprimieren aus |

`/compress` komprimiert den Chat sofort.

Sie können auch den Proxy billion-context verwenden. Wenn in `config.yaml` die Adresse `http://127.0.0.1:8787/bili/` steht, übernimmt der Proxy das Komprimieren. Das Startskript startet `bili`, wenn es nicht läuft. Der Proxy läuft weiter, nachdem Sie Hermes geschlossen haben.

## Dem Agenten dauerhafte Anweisungen geben

Hermes liest die Regeln des Projekts aus `AGENTS.md`, `AGENTS.override.md`, `CLAUDE.md` und `.cursorrules`. `/init` erstellt oder aktualisiert `AGENTS.md`.

`/memory` zeigt, was sich der Agent zwischen den Chats merkt. `hermes-rs memory setup` verbindet einen externen Speicherdienst.

## Wo die Dateien liegen

| Datei | Inhalt |
|---|---|
| `<home>/sessions/<session_id>.json` | Der Chat |
| `<home>/exports/` | Exportierte Chats |
| `<home>/images/` | Angehängte Bilder |
| `<home>/logs/hermes.log` | Das Log |

**Das Log enthält alles unverändert**: Nachrichten, Antworten, Befehle und deren Ausgabe. Ein Passwort in einem Befehl ist dort sichtbar. Nur der Eigentümer der Datei kann sie lesen. Hängen Sie nie das ganze Log an ein öffentliches Issue an.

`logging.max_size_mb` legt die Größe der Log-Datei fest (Standard: 5), `logging.backup_count` die Anzahl der alten Kopien (Standard: 3).

---

[Inhalt](README.md) · Weiter: [Pläne und Ziele](plans-and-goals.md)
