# Telegram-Bot

Diese Seite zeigt, wie Sie einen eigenen Bot verbinden, festlegen, wer ihn nutzen darf, und Aufgaben vom Telefon aus geben.

## Den Bot einrichten

1. Legen Sie in [@BotFather](https://t.me/BotFather) einen Bot an und kopieren Sie sein Token.
2. Speichern Sie das Token: `hermes-rs auth login telegram`.
3. Tragen Sie Ihre numerische Telegram-ID in `<home>/config.yaml` ein:

```yaml
platforms:
  telegram:
    enabled: true
    allowed_users: ["YOUR_TELEGRAM_ID"]
    admin_users: ["YOUR_TELEGRAM_ID"]
    home_channel: "YOUR_TELEGRAM_ID"
```

4. Starten Sie den Bot:

```bash
hermes-rs gateway start
```

Um den Bot mit einem anderen Modell zu betreiben, verwenden Sie `hermes-rs gateway -m MODEL start`.

`home_channel` ist Ihr Chat. Dorthin schreibt der Agent, wenn Sie ihn um eine Nachricht in Telegram bitten. Die Variable `TELEGRAM_HOME_CHANNEL` bewirkt dasselbe.

## Festlegen, wer den Bot nutzen darf

Der Bot antwortet nur den Benutzern aus `allowed_users` und `admin_users`. Diese Regel gilt in privaten Chats, in Gruppen und für die Schaltflächen zur Freigabe. Nachrichten anderer Personen verwirft der Bot und schreibt den Grund ins Log.

**Setzen Sie `admin_users`, wenn mehr als eine Person den Bot nutzt.** Ohne diese Einstellung kann jeder zugelassene Benutzer den Arbeitsordner für alle Chats ändern.

Mit `platforms.telegram.unauthorized_dm_behavior: pair` erhält eine fremde Person eine Anleitung, wie sie um Zugang bittet. Der Bot benachrichtigt den Admin nicht. Ein Admin lässt die Person mit `/approve ID` zu oder lehnt sie mit `/deny ID` ab. Diese Zulassung gilt, bis der Bot neu startet. Für dauerhaften Zugang tragen Sie die ID in `allowed_users` ein.

## In Themen arbeiten

Jedes Thema ist ein eigener Chat mit eigenem Verlauf. So können Sie mehrere Aufgaben nebeneinander laufen lassen.

Um Themen in einem privaten Chat einzuschalten, öffnen Sie die Mini App von BotFather: My bots → Ihr Bot → Bot Settings → Threads Settings → Threaded Mode.

- Eine normale Nachricht außerhalb eines Themas öffnet ein neues Thema. Die erste Zeile wird zu seinem Namen.
- `/new [NAME]` öffnet ein neues Thema mit einer neuen Sitzung.
- `/reset` und `/clear` leeren die Sitzung im selben Thema.
- In einer Gruppe hat ein Thema eine gemeinsame Sitzung für alle Mitglieder. Außerhalb eines Themas hat jede Person eine eigene Sitzung.
- Ein Antwort-Thread in einer gewöhnlichen Gruppe ist kein Thema.

## Die Arbeit verfolgen

Während der Agent arbeitet, zeigt der Bot dessen Überlegungen, Tool-Aufrufe und Text in einer einzigen Nachricht und aktualisiert sie. Nach 3 Minuten schreibt er zusätzlich, was er gerade tut, zum Beispiel `⏳ Working — 3 min — running terminal`.

Die endgültige Antwort kommt als neue Nachricht, damit Ihr Telefon eine Benachrichtigung zeigt. Eine lange Antwort kommt in Teilen von bis zu 4096 Zeichen. Links, Listen und Code behalten ihr Format.

`/reasoning` blendet die Überlegungen in diesem Chat aus oder ein.

## Schreiben, während der Agent arbeitet

| Sie senden | Ergebnis |
|---|---|
| Eine normale Nachricht | Stoppt die aktuelle Runde und startet die nächste. Der bisherige Text bleibt. |
| `/queue TEXT` | Wartet, bis die Runde endet |
| `/steer TEXT` | Korrigiert den Agenten nach seinem nächsten Tool-Aufruf |
| `/btw TEXT` | Stellt eine separate Frage ohne den Kontext des Chats |
| `/stop` | Stoppt die Runde und die Subagenten im Hintergrund, leert die Warteschlange |
| `/status`, `/usage`, `/help` | Antwortet sofort |

Eine normale Nachricht stoppt keine Subagenten im Hintergrund.

## Befehle im Chat

Die meisten Befehle des Terminals funktionieren auch in Telegram, zum Beispiel Pläne, Ziele und `/undo`. `/help` zeigt sie alle. **Sie laufen auf dem Computer des Bots**, deshalb verhalten sich einige anders:

| Befehl | In Telegram |
|---|---|
| `/copy [N]` | Sendet die Antwort als Codeblock. Ein Tippen kopiert sie. |
| `/paste`, `/image PATH` | Nimmt das Bild vom Computer des Bots |
| `/cd PATH` | Wechselt den Ordner für alle Chats. Mit `admin_users` kann das nur ein Admin. |
| `/export NAME` | Schreibt die Datei in `<home>/exports` und sendet sie in den Chat. Mit `admin_users` kann das nur ein Admin. |
| `/diff`, `/config` | Sendet eine Datei, wenn die Ausgabe lang ist |
| `/config set` | Wird abgelehnt. Verwenden Sie `/model`, `/personality` oder die Konfigurationsdatei. |
| `/init [NOTES]` | Stellt eine Aufgabe in die Warteschlange: Der Agent schreibt `AGENTS.md` |

Sie können dem Bot auch ein Foto senden. Ein Modell, das sehen kann, erhält es als Bild.

## Gefährliche Befehle freigeben

Der Bot zeigt eine Karte mit dem Befehl, dem Grund und Schaltflächen. Wenn innerhalb von 5 Minuten niemand antwortet, läuft der Befehl nicht. [Berechtigungen und Risiken](permissions.md) erklärt jede Schaltfläche.

---

[Inhalt](README.md) · Weiter: [Telegram: Skripte und Neustarts](telegram-operations.md)
