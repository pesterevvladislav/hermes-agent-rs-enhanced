# Telegram: Skripte und Neustarts

Diese Seite richtet sich an die Person, die den Bot betreibt. Sie zeigt, wie Sie Nachrichten aus einem Skript senden, ein Thema mit einem Terminal-Chat verbinden und den Bot neu starten, ohne Arbeit zu verlieren.

## Eine Nachricht aus einem Skript senden

```bash
hermes-rs send --to telegram:CHAT_ID "Build finished"
hermes-rs send --to telegram:CHAT_ID:THREAD_ID "Build finished"
hermes-rs send --to telegram:CHAT_ID --new-topic "Build" "Build started"
```

`--new-topic` legt ein Thema in einem privaten Chat an und gibt dessen Adresse aus, auch mit `-q`, das die Erfolgsmeldung ausblendet. Der Bot braucht dafür den Threaded Mode. Der Befehl liest den Text auch von stdin.

Der Agent braucht diesen Befehl nicht. Er sendet Nachrichten mit seinem Tool `send_message`.

Der Text ist Markdown. `platforms.telegram.parse_markdown: false` sendet reinen Text. Diese Einstellung gilt auch für die Antworten des Bots.

## Woher das Token kommt

Hermes sucht das Token in dieser Reihenfolge:

1. `TELEGRAM_BOT_TOKEN` in der Umgebung;
2. `TELEGRAM_BOT_TOKEN` in `<home>/.env`;
3. `platforms.telegram.token` in `config.yaml`.

`platforms.telegram.base_url: http://HOST:PORT` sendet die Anfragen an Ihren eigenen Bot-API-Server.

## Einen Terminal-Chat in Telegram fortsetzen

Wenn ein Terminal-Chat in ein Thema schreibt, wird dieses Thema zum Thema des Chats.

- Ihre Nachricht im Thema kommt im geöffneten Terminal als Eingabe an und unterbricht die aktuelle Runde.
- Eine Antwort auf die Nachricht eines Subagenten geht an diesen Subagenten.
- Ist das Terminal geschlossen, führt der Bot die Runde im Ordner des Chats aus und antwortet im Thema.
- Ein Text aus Telegram gibt niemals einen gefährlichen Befehl des Terminals frei.

| Einstellung in `platforms.telegram` | Ergebnis |
|---|---|
| `autostart: false` | Das Terminal startet den Bot nicht |
| `report_turns: true` | Die Antwort jeder Runde im Terminal geht auch in das Thema |

Der Agent liest sein Thema mit dem Tool `read_topic`.

## Den Bot neu starten, ohne Arbeit zu verlieren

```bash
hermes-rs gateway restart --detach
```

Ein eigener Prozess wartet, bis alle Runden, Subagenten, Hintergrundaufgaben und geplanten Aufgaben beendet sind. Das Warten hat kein Zeitlimit, und der Bot antwortet weiter. Danach startet der neue Bot mit denselben Argumenten, demselben Ordner und derselben Umgebung.

Hermes beobachtet den neuen Bot 15 Sekunden lang. Startet er nicht, startet wieder das vorherige Programm aus `<home>/backup/hermes-gateway-prev`. Das Log ist `<home>/logs/gateway-restart.log`.

Um einen anderen Build zu starten, fügen Sie `--binary PATH` hinzu.

`gateway restart` ohne `--detach` stoppt die Arbeit sofort und startet den Bot in diesem Terminal. Laufende Subagenten gehen verloren.

## Was nach einem Neustart bleibt

- Chats und ihre Einstellungen bleiben in `<home>/gateway/sessions`.
- Eine Runde, die der Neustart abgebrochen hat, läuft weiter, wenn die letzte Aktivität in ihrem Chat weniger als 1 Stunde zurückliegt.
- Der Modus `/yolo` ist nach einem Neustart ausgeschaltet.
- `gateway restart` beantwortet die Nachrichten, die während des Neustarts kamen. `gateway start` beantwortet keine Nachrichten, die kamen, während der Bot ausgeschaltet war.

## Wenn Telegram die Anfragen begrenzt

Wenn Telegram mit dem Fehler 429 antwortet, gibt `send` die Wartezeit aus, wartet und versucht es erneut. Der Befehl wartet höchstens 3-mal. Verlangt Telegram mehr als 300 Sekunden, schlägt der Befehl sofort fehl.

`hermes-rs -v send …` zeigt jede Anfrage ohne den Text und ohne das Token. Für den Bot setzen Sie `RUST_LOG=hermes_gateway=debug`.

Wenn das Terminal den Bot gestartet hat, ist sein Log `<home>/logs/gateway-autostart.log`.

---

[Inhalt](README.md) · Weiter: [Berechtigungen und Risiken](permissions.md)
