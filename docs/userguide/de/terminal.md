# Terminal

Diese Seite zeigt, wie Sie im Terminal-Chat arbeiten: eine Nachricht eingeben, Dateien anhängen, den Bildschirm lesen und den Agenten korrigieren, während er arbeitet.

## Eine Datei mit @ finden

Geben Sie `@` und einen Teil des Pfads ein. Hermes durchsucht den gesamten Ordnerbaum im Hintergrund und zeigt die Treffer sofort.

Die Suche überspringt Dateien aus `.gitignore`. Mit `display.respect_gitignore: false` sehen Sie auch diese Dateien. Um eine versteckte Datei zu finden, beginnen Sie mit einem Punkt, zum Beispiel `@.gitignore`.

## Ein Bild anhängen

| Aktion | Ergebnis |
|---|---|
| Ctrl+V oder `/paste` | Hängt das Bild aus der Zwischenablage an |
| `/image PATH` | Hängt eine Bilddatei an |
| Ein Bild in das Fenster ziehen | Hängt dieses Bild an |

Hermes akzeptiert PNG, JPEG, GIF und WebP. Ein großes Bild verkleinert Hermes und legt eine Kopie in `<home>/images` ab.

Das Bild erscheint im Eingabefeld als `[Image #1]`. Ein Backspace entfernt die ganze Markierung, und das Bild wird nicht gesendet. Ein langer eingefügter Text verhält sich genauso.

Wenn das Modell keine Bilder sehen kann, verwendet Hermes das Tool `vision_analyze`. Fehlt dieses Tool, bleibt Ihre Nachricht im Eingabefeld, und Hermes nennt Ihnen den Grund.

## Die Arbeit verfolgen

Überlegungen, Text und Tool-Aufrufe erscheinen in der Reihenfolge, in der sie entstehen. Jeder Tool-Aufruf ist eine Zeile:

```text
💻 $ cargo test  12.4s
```

Ein fehlgeschlagener Aufruf beginnt mit einem roten `✗` und endet mit dem Grund, zum Beispiel `[exit 1]`. Die endgültige Antwort steht unter der Überschrift `☤ Hermes`.

| Was Sie tun möchten | Was Sie verwenden |
|---|---|
| Die Ausgabe des letzten Aufrufs öffnen | Enter bei leerem Eingabefeld während der Arbeit |
| Überlegungen aus- oder einblenden | `/reasoning` |
| Überlegungen von Anfang an ausblenden | `display.show_reasoning: false` |
| Die Tool-Zeilen aus- oder einblenden | `/verbose` |
| Die Emojis durch Punkte ersetzen | `display.tool_icons: false` |
| Den Vollbildmodus verwenden | `hermes-rs --fullscreen` |

## Die Statuszeile lesen

Die Zeile unter dem Eingabefeld zeigt das Modell, die Größe des Kontexts und diese Zeichen:

| Zeichen | Bedeutung |
|---|---|
| `◎` | Teil des Prompts, der aus dem Cache kam |
| `●` oder `○ cold` | Der Prompt-Cache ist aktiv (mit den verbleibenden Minuten) oder abgelaufen |
| `◷` | Mittlere Dauer einer Anfrage |
| `↑` | Geschwindigkeit |
| `⏲` | Dauer der letzten Runde |
| `✓` | Zeit seit der letzten Antwort |

Die Zeile zeigt außerdem das Alter des Chats, den Ordner und den Git-Branch. Ein schmales Fenster zeigt weniger Angaben.

## Schreiben, während der Agent arbeitet

Eine Nachricht, die Sie während der Arbeit senden, kommt in eine Warteschlange.

| Taste | Ergebnis |
|---|---|
| Enter | Stellt die Nachricht an das Ende der Warteschlange. Die aktuelle Runde läuft weiter. |
| ↑ bei leerem Eingabefeld | Öffnet eine wartende Nachricht zum Bearbeiten. Enter stellt sie wieder an den Anfang. |
| Ctrl+X, dann Ctrl+S | Sendet die Warteschlange jetzt. Wartet eine normale Nachricht, stoppt die aktuelle Runde. |
| Ctrl+Enter | Tut dasselbe in einem Terminal mit dem Kitty-Tastaturprotokoll |
| Ctrl+X auf einer wartenden Nachricht | Löscht sie. Ctrl+S direkt danach sendet den gelöschten Text zuerst. |
| Esc nach Ctrl+X | Bricht das Warten auf die zweite Taste ab |

Hermes fasst normale Nachrichten zu einer Anfrage zusammen, bis zur ersten Zeile mit `/command` oder `!`. Befehle laufen einzeln nacheinander.

Die Kopfzeile der Warteschlange zeigt, welche Tasten in Ihrem Terminal funktionieren. Wenn Ctrl+Enter wie Enter wirkt, verwenden Sie Ctrl+X, dann Ctrl+S. In WezTerm setzen Sie `enable_kitty_keyboard = true` in `wezterm.lua`.

Um den Agenten zu korrigieren, ohne ihn anzuhalten, geben Sie `/steer TEXT` ein. Der Agent liest den Text nach seinem nächsten Tool-Aufruf.

## Die Arbeit stoppen

| Befehl | Was stoppt |
|---|---|
| Ctrl+C | Die aktuelle Runde. Subagenten im Hintergrund arbeiten weiter. |
| `/stop` | Die aktuelle Runde und alle Subagenten im Hintergrund |

Hermes beendet die Anfrage an das Modell und fordert den laufenden Befehl auf, sich zu beenden. Nach 2 Sekunden beendet Hermes den Befehl zwangsweise. Der fertige Teil der Antwort bleibt im Chat.

## Das Programm neu starten

`/restart` startet Hermes im selben Terminal neu und öffnet denselben Chat. Verwenden Sie den Befehl nach einem neuen Build. Das Modell, das Ziel, die Warteschlange und die Subagenten im Hintergrund bleiben erhalten und laufen weiter.

- Während einer Runde stoppt `/restart` zuerst die Runde. Der Agent erhält den Hinweis, den abgebrochenen Aufruf zu prüfen.
- Ein Hintergrundbefehl des Tools `terminal` läuft weiter. Ein Prozess, dessen Ausgabe Hermes liest, stoppt, und der Agent erhält einen Hinweis darauf.
- Wartende Zeilen, die mit `/` oder `!` beginnen, zeigt Hermes nur an und führt sie nicht aus.
- Fehlt die Programmdatei, verweigert Hermes den Neustart, und nichts stoppt.

---

[Inhalt](README.md) · Weiter: [Sitzungen und Verlauf](sessions.md)
